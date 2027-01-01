use super::render::AlsaSink;
use crate::player::control::ControlSignal;
use crate::player::output::{AudioFrames, AudioSink, SinkMeasurement};
use alsa::pcm::State;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

fn is_alsa_disconnected(errno: i32) -> bool {
    matches!(errno, libc::ENODEV | libc::ENXIO | libc::EBADFD | libc::EIO)
}

impl AudioSink for AlsaSink {
    fn close(&mut self) -> Result<(), String> {
        if self.closed {
            return Ok(());
        }
        if self.pcm.state() != State::Disconnected
            && let Err(err) = self.pcm.drop()
            && !is_alsa_disconnected(err.errno())
        {
            return Err(format!("ALSA stop/release: {err}"));
        }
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
            let Some(count) = self.query_ready_count(total - accepted, cancel)? else {
                continue;
            };
            if count == 0 {
                break;
            }
            self.pack_staging(frames, accepted, count, volume);
            let write_result = self.pcm.io_bytes().writei(&self.staging[..count * stride]);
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
        let state = self.pcm.state();
        if !self.paused && state == State::Running {
            if !self.can_pause {
                return Err(
                    "ALSA endpoint cannot retain paused audio; reopen from presentation checkpoint."
                        .into(),
                );
            }
            if let Err(err) = self.pcm.pause(true)
                && !is_alsa_disconnected(err.errno())
            {
                return Err(format!("ALSA pause: {err}"));
            }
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
                Err(e) if e.errno() == libc::EINTR => continue,
                Err(e) if e.errno() == libc::EPIPE => {
                    self.recover_epipe("ALSA fade-out prepare")?;
                }
                Err(e) => return Err(format!("ALSA fade-out: {e}")),
            }
        }
        self.wait_fade_drain(epoch, deadline, &not_cancelled)
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        if self.pcm.state() == State::Prepared && self.pcm.delay().unwrap_or(0) > 0 {
            self.pcm
                .start()
                .map_err(|e| format!("ALSA short stream start: {e}"))?;
        }
        let deadline = Instant::now()
            + Duration::from_millis(self.buffer as u64 * 1000 / u64::from(self.rate.max(1)) + 250);
        while self.pcm.state() != State::XRun && !cancel.load(Ordering::Acquire) {
            match self.pcm.delay() {
                Ok(n) if n <= 0 => break,
                Ok(_) => {}
                Err(e) if e.errno() == libc::EPIPE => {
                    self.underruns += 1;
                    let _ = self.pcm.prepare();
                    break;
                }
                Err(e) => return Err(e.to_string()),
            }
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

impl AlsaSink {
    fn wait_fade_drain(
        &mut self,
        epoch: Option<u64>,
        deadline: Instant,
        not_cancelled: &AtomicBool,
    ) -> Result<(), String> {
        while self.pcm.state() == State::Running {
            match self.pcm.delay() {
                Ok(n) if n <= 0 => break,
                Ok(_) => {}
                Err(e) if e.errno() == libc::EPIPE => {
                    self.recover_epipe("ALSA fade-out drain prepare")?;
                    break;
                }
                Err(e) => return Err(e.to_string()),
            }
            if self.control.as_ref().map(|c| c.epoch()) != epoch {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("ALSA fade-out drain timed out".into());
            }
            self.wait(not_cancelled, true)?;
        }
        Ok(())
    }
}

impl Drop for AlsaSink {
    fn drop(&mut self) {
        let _ = self.pcm.drop();
        #[cfg(debug_assertions)]
        if self.underruns > 0 {
            eprintln!("ALSA session underruns: {}", self.underruns);
        }
    }
}
