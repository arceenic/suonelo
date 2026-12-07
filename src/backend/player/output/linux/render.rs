use super::formats::Accepted;
use crate::player::control::ControlSignal;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{
    AudioFrames, AudioSink, GainPolicy, PcmTarget, SinkMeasurement, load_volume, write_pcm_bytes,
};
use alsa::pcm::{PCM, State};
use alsa::poll::Descriptors;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub(super) struct AlsaSink {
    pcm: PCM,
    channels: usize,
    rate: u32,
    target: PcmTarget,
    preserve: bool,
    period: usize,
    buffer: usize,
    can_pause: bool,
    paused: bool,
    staging: Vec<u8>,
    processor: RenderProcessor,
    control: Option<Arc<ControlSignal>>,
    poll: Vec<libc::pollfd>,
    submitted: u64,
    underruns: u64,
    fade: Vec<u8>,
    closed: bool,
}

impl AlsaSink {
    pub(super) fn new(pcm: PCM, actual: &Accepted, preserve: bool) -> Result<Self, String> {
        let mut poll = pcm
            .get()
            .map_err(|e| format!("ALSA poll descriptors: {e}"))?;
        poll.push(libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        });
        let channels = usize::from(actual.format.channels);
        let samples = actual.period * channels;
        let mut processor = RenderProcessor::new(
            actual.format.sample_rate,
            samples,
            actual.target != PcmTarget::F32Le,
        );
        if !preserve {
            processor.discontinuity();
        }
        Ok(Self {
            pcm,
            channels,
            rate: actual.format.sample_rate,
            target: actual.target,
            preserve,
            period: actual.period,
            buffer: actual.buffer,
            can_pause: actual.can_pause,
            paused: false,
            staging: vec![0; samples * actual.target.bytes_per_sample()],
            processor,
            control: None,
            poll,
            submitted: 0,
            underruns: 0,
            fade: vec![
                0;
                (actual.format.sample_rate / 200).max(2) as usize
                    * channels
                    * actual.target.bytes_per_sample()
            ],
            closed: false,
        })
    }

    fn wait(&mut self, cancel: &AtomicBool, draining: bool) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let n = self.poll.len() - 1;
        // During drain a writable PCM remains level-triggered; wait only on control
        // until the measured next period, avoiding a hot POLLOUT loop near EOF.
        let result = if draining {
            let timeout = (self.period as u64 * 1000 / u64::from(self.rate.max(1))).max(1) as i32;
            alsa::poll::poll(&mut self.poll[n..], timeout)
        } else {
            alsa::poll::poll(&mut self.poll, 1000)
        };
        if let Err(error) = result {
            if error.errno() != libc::EINTR {
                return Err(format!("ALSA poll: {error}"));
            }
        }
        if let Some(control) = &self.control {
            control.consume_readiness();
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        if !draining {
            let flags = self
                .pcm
                .revents(&self.poll[..n])
                .map_err(|e| e.to_string())?;
            if flags.intersects(alsa::poll::Flags::HUP | alsa::poll::Flags::NVAL) {
                return Err("ALSA selected endpoint disconnected.".into());
            }
        }
        Ok(true)
    }
}

impl AudioSink for AlsaSink {
    fn close(&mut self) -> Result<(), String> {
        if self.closed {
            return Ok(());
        }
        self.pcm
            .drop()
            .map_err(|e| format!("ALSA stop/release: {e}"))?;
        self.closed = true;
        self.paused = true;
        Ok(())
    }
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        self.poll.last_mut().expect("control descriptor").fd = control.readiness_fd();
        self.control = Some(control);
    }
    fn measurement(&self) -> SinkMeasurement {
        SinkMeasurement {
            submitted_frames: self.submitted,
            downstream_queue_frames: self.pcm.delay().ok().map(|n| n.max(0) as u64),
            period_frames: self.period as u32,
            underruns: self.underruns,
            low_watermark_frames: self.period as u32,
            high_watermark_frames: (self.period * 2).min(self.buffer) as u32,
            ..SinkMeasurement::default()
        }
    }
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        let total = frames.frame_count(self.channels);
        let stride = self.channels * self.target.bytes_per_sample();
        let mut accepted = 0;
        while accepted < total && !cancel.load(Ordering::Acquire) {
            let available = match self.pcm.avail_update() {
                Ok(n) => n.max(0) as usize,
                Err(e) if e.errno() == libc::EPIPE => {
                    self.underruns += 1;
                    self.pcm
                        .prepare()
                        .map_err(|e| format!("ALSA underrun prepare: {e}"))?;
                    continue;
                }
                Err(e) => return Err(format!("ALSA avail: {e}")),
            };
            let queued = self
                .pcm
                .delay()
                .map_err(|e| format!("ALSA queued delay: {e}"))?
                .max(0) as usize;
            let high = (self.period * 2).min(self.buffer);
            let count = (total - accepted)
                .min(self.period)
                .min(available)
                .min(high.saturating_sub(queued));
            if count == 0 {
                if !self.wait(cancel, false)? {
                    break;
                }
                continue;
            }
            let slice = match frames {
                AudioFrames::I32 {
                    samples,
                    bits_per_sample,
                } => AudioFrames::I32 {
                    samples: &samples[accepted * self.channels..],
                    bits_per_sample,
                },
                AudioFrames::F32 { samples } => AudioFrames::F32 {
                    samples: &samples[accepted * self.channels..],
                },
            };
            let output = &mut self.staging[..count * stride];
            if self.preserve {
                write_pcm_bytes(
                    output,
                    slice,
                    0,
                    count,
                    self.channels,
                    self.target,
                    GainPolicy::Preserve.with_target(volume),
                );
            } else {
                self.processor.pack(
                    output,
                    slice,
                    self.channels,
                    self.target,
                    load_volume(volume),
                );
            }
            let write_result = self.pcm.io_bytes().writei(output);
            match write_result {
                Ok(n) => {
                    accepted += n;
                    self.submitted += n as u64;
                }
                Err(e) if e.errno() == libc::EAGAIN => {
                    if !self.wait(cancel, false)? {
                        break;
                    }
                }
                Err(e) if e.errno() == libc::EINTR => continue,
                Err(e) if e.errno() == libc::EPIPE => {
                    self.underruns += 1;
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    self.pcm
                        .prepare()
                        .map_err(|e| format!("ALSA underrun prepare: {e}"))?;
                }
                Err(e) => return Err(format!("ALSA render failed; reopen selected endpoint: {e}")),
            }
        }
        Ok(accepted)
    }
    fn pause(&mut self) -> Result<(), String> {
        if !self.paused && self.pcm.state() == State::Running {
            if !self.can_pause {
                return Err("ALSA endpoint cannot retain paused audio; reopen from presentation checkpoint.".into());
            }
            self.pcm
                .pause(true)
                .map_err(|e| format!("ALSA pause: {e}"))?;
        }
        self.paused = true;
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        if self.paused && self.pcm.state() == State::Paused {
            self.pcm
                .pause(false)
                .map_err(|e| format!("ALSA resume: {e}"))?;
        }
        self.paused = false;
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        self.pcm
            .drop()
            .map_err(|e| format!("ALSA flush/drop: {e}"))?;
        self.pcm
            .prepare()
            .map_err(|e| format!("ALSA flush/prepare: {e}"))?;
        self.submitted = 0;
        self.paused = false;
        if !self.preserve {
            self.processor.discontinuity();
        }
        Ok(())
    }
    fn fade_out(&mut self) -> Result<(), String> {
        if self.preserve || self.paused || self.pcm.state() != State::Running {
            return Ok(());
        }
        let epoch = self.control.as_ref().map(|c| c.epoch());
        self.processor
            .fade_to_silence(&mut self.fade, self.channels, self.target);
        let stride = self.channels * self.target.bytes_per_sample();
        let mut offset = 0;
        let deadline = Instant::now() + Duration::from_millis(100);
        let not_cancelled = AtomicBool::new(false);
        while offset < self.fade.len() / stride {
            if self.control.as_ref().map(|c| c.epoch()) != epoch {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("ALSA processed fade-out timed out".into());
            }
            let write_result = self.pcm.io_bytes().writei(&self.fade[offset * stride..]);
            match write_result {
                Ok(frames) => offset += frames,
                Err(e) if e.errno() == libc::EAGAIN => {
                    self.wait(&not_cancelled, false)?;
                }
                Err(e) => return Err(format!("ALSA fade-out: {e}")),
            }
        }
        while self.pcm.state() == State::Running && self.pcm.delay().map_err(|e| e.to_string())? > 0
        {
            if self.control.as_ref().map(|c| c.epoch()) != epoch {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("ALSA fade-out drain timed out".into());
            }
            self.wait(&not_cancelled, true)?;
        }
        Ok(())
    }
    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        if self.pcm.state() == State::Prepared && self.pcm.delay().unwrap_or(0) > 0 {
            self.pcm
                .start()
                .map_err(|e| format!("ALSA short stream start: {e}"))?;
        }
        let deadline = Instant::now()
            + Duration::from_millis(self.buffer as u64 * 1000 / u64::from(self.rate.max(1)) + 250);
        while self.pcm.state() != State::XRun
            && self.pcm.delay().map_err(|e| e.to_string())? > 0
            && !cancel.load(Ordering::Acquire)
        {
            if Instant::now() >= deadline {
                return Err("ALSA drain timed out.".into());
            }
            if !self.wait(cancel, true)? {
                break;
            }
        }
        Ok(())
    }
}
impl Drop for AlsaSink {
    fn drop(&mut self) {
        let _ = self.pcm.drop();
        if self.underruns > 0 {
            eprintln!("ALSA session underruns: {}", self.underruns);
        }
    }
}
