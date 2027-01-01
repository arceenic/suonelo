use super::formats::Accepted;
use crate::player::control::ControlSignal;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{AudioFrames, GainPolicy, PcmTarget, load_volume, write_pcm_bytes};
use alsa::pcm::{PCM, State};
use alsa::poll::Descriptors;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub(super) struct AlsaSink {
    pub(super) pcm: PCM,
    pub(super) channels: usize,
    pub(super) rate: u32,
    pub(super) target: PcmTarget,
    pub(super) preserve: bool,
    pub(super) period: usize,
    pub(super) buffer: usize,
    pub(super) can_pause: bool,
    pub(super) paused: bool,
    pub(super) staging: Vec<u8>,
    pub(super) processor: RenderProcessor,
    pub(super) control: Option<Arc<ControlSignal>>,
    pub(super) poll: Vec<libc::pollfd>,
    pub(super) submitted: u64,
    pub(super) underruns: u64,
    pub(super) fade: Vec<u8>,
    pub(super) closed: bool,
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

    pub(super) fn wait_control_ms(
        &mut self,
        cancel: &AtomicBool,
        timeout_ms: i32,
    ) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let n = self.poll.len() - 1;
        if let Err(error) = alsa::poll::poll(&mut self.poll[n..], timeout_ms.max(1))
            && error.errno() != libc::EINTR
        {
            return Err(format!("ALSA control poll: {error}"));
        }
        if let Some(control) = &self.control {
            control.consume_readiness();
        }
        Ok(!cancel.load(Ordering::Acquire))
    }

    pub(super) fn wait(&mut self, cancel: &AtomicBool, draining: bool) -> Result<bool, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        if draining {
            let timeout =
                (self.period as u64 * 1000 / u64::from(self.rate.max(1))).clamp(1, 1000) as i32;
            return self.wait_control_ms(cancel, timeout);
        }
        let n = self.poll.len() - 1;
        if let Err(error) = alsa::poll::poll(&mut self.poll, 1000)
            && error.errno() != libc::EINTR
        {
            return Err(format!("ALSA poll: {error}"));
        }
        if let Some(control) = &self.control {
            control.consume_readiness();
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(false);
        }
        let flags = self
            .pcm
            .revents(&self.poll[..n])
            .map_err(|e| e.to_string())?;
        if flags.intersects(alsa::poll::Flags::HUP | alsa::poll::Flags::NVAL) {
            return Err("ALSA selected endpoint disconnected.".into());
        }
        Ok(true)
    }

    pub(super) fn recover_epipe(&mut self, context: &str) -> Result<(), String> {
        self.underruns += 1;
        self.pcm.prepare().map_err(|e| format!("{context}: {e}"))
    }

    pub(super) fn query_ready_count(
        &mut self,
        remaining: usize,
        cancel: &AtomicBool,
    ) -> Result<Option<usize>, String> {
        let available = match self.pcm.avail_update() {
            Ok(n) => n.max(0) as usize,
            Err(e) if e.errno() == libc::EPIPE => {
                self.recover_epipe("ALSA underrun prepare")?;
                return Ok(None);
            }
            Err(e) => return Err(format!("ALSA avail: {e}")),
        };
        let queued = match self.pcm.delay() {
            Ok(n) => n.max(0) as usize,
            Err(e) if e.errno() == libc::EPIPE => {
                self.recover_epipe("ALSA delay underrun prepare")?;
                return Ok(None);
            }
            Err(e) => return Err(format!("ALSA queued delay: {e}")),
        };
        let high = (self.period * 2).min(self.buffer);
        let headroom = high.saturating_sub(queued);
        let count = remaining.min(self.period).min(available).min(headroom);
        if count > 0 {
            return Ok(Some(count));
        }
        if available == 0 {
            if !self.wait(cancel, false)? {
                return Ok(Some(0));
            }
            return Ok(None);
        }
        // `available > 0` while `queued >= high`: polling PCM POLLOUT would spin 100% CPU.
        if self.pcm.state() == State::Prepared && queued > 0 {
            let _ = self.pcm.start();
        }
        let excess = queued
            .saturating_sub(high)
            .saturating_add(1)
            .min(self.period);
        let wait_ms = ((excess as u64 * 1000) / u64::from(self.rate.max(1))).clamp(1, 20) as i32;
        if !self.wait_control_ms(cancel, wait_ms)? {
            return Ok(Some(0));
        }
        Ok(None)
    }

    pub(super) fn pack_staging(
        &mut self,
        frames: AudioFrames<'_>,
        accepted: usize,
        count: usize,
        volume: &AtomicU32,
    ) {
        let stride = self.channels * self.target.bytes_per_sample();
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
    }
}
