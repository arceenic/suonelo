use super::{
    AudioFrames, AudioSink, GainPolicy, EXCLUSIVE_FALLBACK_REASON, LOSSY_SHARED_REASON, OpenedOutput,
    OutputRequest, PcmTarget, signal_path, write_pcm_bytes,
};
use crate::player::dto::{AudioDeviceDto, SignalPathMode};
use alsa::ctl::{Ctl, DeviceIter};
use alsa::device_name::HintIter;
use alsa::pcm::{Access, Format, HwParams, PCM, State};
use alsa::{Direction, ValueOr};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

fn is_direct_hardware(id: &str) -> bool {
    id.starts_with("hw:") || id.starts_with("iec958:") || id.starts_with("hdmi:")
}

fn push_unique(out: &mut Vec<AudioDeviceDto>, seen: &mut HashSet<String>, dto: AudioDeviceDto) {
    if seen.insert(dto.id.clone()) {
        out.push(dto);
    }
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    push_unique(
        &mut out,
        &mut seen,
        AudioDeviceDto {
            id: "default".into(),
            name: "System Default (ALSA)".into(),
            is_default: true,
            supports_exclusive: false,
        },
    );

    if let Ok(cards) = std::panic::catch_unwind(|| alsa::card::Iter::new().flatten().collect::<Vec<_>>()) {
        for card in cards {
            let Ok(ctl) = Ctl::from_card(&card, false) else { continue };
            let card_info = ctl.card_info().ok();
            let card_id = card_info
                .as_ref()
                .and_then(|i| i.get_id().ok())
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| card.get_index().to_string());
            let card_name = card_info
                .as_ref()
                .and_then(|i| i.get_name().ok())
                .map(str::to_string)
                .or_else(|| card.get_name().ok())
                .unwrap_or_else(|| card_id.clone());

            for dev in DeviceIter::new(&ctl) {
                let Ok(info) = ctl.pcm_info(dev as u32, 0, Direction::Playback) else { continue };
                let dev_name = info.get_name().unwrap_or("Playback").trim().to_string();
                let id = format!("hw:{card_id},{dev}");
                let name = if dev_name.is_empty() { card_name.clone() } else { format!("{card_name} — {dev_name}") };
                push_unique(&mut out, &mut seen, AudioDeviceDto { id, name, is_default: false, supports_exclusive: true });
            }
        }
    }

    if let Ok(hints) = HintIter::new_str(None, "pcm") {
        for h in hints {
            let Some(id) = h.name else { continue };
            if h.direction == Some(Direction::Capture) || !is_allowed_hint(&id) { continue; }
            let name = h
                .desc
                .map(|d| d.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" — "))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| id.clone());
            push_unique(&mut out, &mut seen, AudioDeviceDto { supports_exclusive: is_direct_hardware(&id), id, name, is_default: false });
        }
    }

    Ok(out)
}

fn is_allowed_hint(id: &str) -> bool {
    id.starts_with("iec958:") || id.starts_with("hdmi:") || matches!(id, "pipewire" | "pulse")
}

fn target_for_format(fmt: Format) -> PcmTarget {
    match fmt {
        Format::S16LE => PcmTarget::S16Le,
        Format::S243LE => PcmTarget::S24PackedLe,
        Format::S24LE => PcmTarget::S24In32LsbLe,
        Format::FloatLE => PcmTarget::F32Le,
        _ => PcmTarget::S24In32MsbLe,
    }
}

fn configure_pcm(pcm: &PCM, channels: u16, rate: u32, fmt: Format, exact_rate: bool) -> Result<bool, String> {
    let hwp = HwParams::any(pcm).map_err(|e| format!("ALSA HwParams failed: {e}"))?;
    if exact_rate {
        hwp.set_rate_resample(false).map_err(|e| format!("ALSA rate_resample failed: {e}"))?;
        hwp.test_rate(rate).map_err(|_| "Sample rate unsupported by hardware.".to_string())?;
    } else {
        let _ = hwp.set_rate_resample(true);
    }
    hwp.set_access(Access::RWInterleaved).map_err(|e| format!("ALSA set_access failed: {e}"))?;
    hwp.set_channels(u32::from(channels)).map_err(|e| format!("ALSA channels unsupported: {e}"))?;
    hwp.set_format(fmt).map_err(|e| format!("ALSA format unsupported: {e}"))?;
    hwp.set_rate(rate, ValueOr::Nearest).map_err(|e| format!("ALSA rate failed: {e}"))?;
    if exact_rate && hwp.get_rate().map_err(|e| format!("ALSA get_rate failed: {e}"))? != rate {
        return Err("Hardware altered requested sample rate.".into());
    }
    let _ = hwp.set_buffer_time_near(100_000, ValueOr::Nearest);
    let _ = hwp.set_period_time_near(20_000, ValueOr::Nearest);
    pcm.hw_params(&hwp).map_err(|e| format!("ALSA hw_params failed: {e}"))?;
    let can_pause = hwp.can_pause();
    pcm.prepare().map_err(|e| format!("ALSA prepare failed: {e}"))?;
    Ok(can_pause)
}

fn open_exclusive(dev: &str, req: &OutputRequest) -> Result<OpenedOutput, String> {
    let pcm = PCM::new(dev, Direction::Playback, true).map_err(|e| format!("ALSA exclusive open failed: {e}"))?;
    let candidates = if req.bits_per_sample <= 16 {
        &[Format::S16LE, Format::S243LE, Format::S32LE, Format::S24LE][..]
    } else {
        &[Format::S243LE, Format::S32LE, Format::S24LE][..]
    };
    for &fmt in candidates {
        if let Ok(can_pause) = configure_pcm(&pcm, req.channels, req.sample_rate, fmt, true) {
            return Ok(OpenedOutput {
                sink: Box::new(AlsaSink { pcm, channels: req.channels, sample_rate: req.sample_rate, target: target_for_format(fmt), gain_policy: GainPolicy::Preserve, can_pause, paused: false, staging: Vec::new() }),
                signal_path: signal_path(req, SignalPathMode::BitPerfect, None),
                volume_control: None,
            });
        }
    }
    Err("No matching hardware ALSA integer format.".into())
}

fn shared_candidates(device_id: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(id) = device_id.filter(|s| !s.is_empty() && *s != "default") {
        if let Some(rest) = id.strip_prefix("hw:") {
            out.push(format!("plughw:{rest}"));
        }
        out.push(id.to_string());
    }
    if !out.iter().any(|d| d == "default") {
        out.push("default".into());
    }
    out
}

fn open_shared(req: &OutputRequest, mode: SignalPathMode, reason: Option<String>) -> Result<OpenedOutput, String> {
    let mut last_err = String::new();
    for name in shared_candidates(req.device_id.as_deref()) {
        let Ok(pcm) = PCM::new(&name, Direction::Playback, true) else { continue };
        for fmt in [Format::FloatLE, Format::S32LE, Format::S16LE] {
            match configure_pcm(&pcm, req.channels, req.sample_rate, fmt, false) {
                Ok(can_pause) => {
                    return Ok(OpenedOutput {
                        sink: Box::new(AlsaSink { pcm, channels: req.channels, sample_rate: req.sample_rate, target: target_for_format(fmt), gain_policy: GainPolicy::Shared, can_pause, paused: false, staging: Vec::new() }),
                        signal_path: signal_path(req, mode, reason),
                        volume_control: None,
                    });
                }
                Err(err) => last_err = err,
            }
        }
    }
    Err(if last_err.is_empty() { "Unable to open ALSA playback device.".into() } else { last_err })
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    if req.bit_perfect && req.is_lossless {
        if let Some(dev) = req.device_id.as_deref().filter(|id| is_direct_hardware(id))
            && let Ok(opened) = open_exclusive(dev, req)
        {
            return Ok(opened);
        }
        return open_shared(req, SignalPathMode::FallbackShared, Some(EXCLUSIVE_FALLBACK_REASON.into()));
    }
    let (mode, reason) = if req.bit_perfect && !req.is_lossless {
        (SignalPathMode::FallbackShared, Some(LOSSY_SHARED_REASON.into()))
    } else {
        (SignalPathMode::Shared, None)
    };
    open_shared(req, mode, reason)
}

struct AlsaSink {
    pcm: PCM,
    channels: u16,
    sample_rate: u32,
    target: PcmTarget,
    gain_policy: GainPolicy,
    can_pause: bool,
    paused: bool,
    staging: Vec<u8>,
}

impl AudioSink for AlsaSink {
    fn write(&mut self, frames: AudioFrames<'_>, volume_bits: &AtomicU32, cancel: &AtomicBool) -> Result<usize, String> {
        let ch = usize::from(self.channels);
        let total = frames.frame_count(ch);
        let frame_bytes = self.target.bytes_per_sample() * ch;
        self.staging.resize(total * frame_bytes, 0);
        write_pcm_bytes(&mut self.staging, frames, 0, total, ch, self.target, self.gain_policy.with_target(volume_bits));
        let mut written_frames = 0_usize;
        while written_frames < total && !cancel.load(Ordering::Relaxed) {
            let slice = &self.staging[written_frames * frame_bytes..total * frame_bytes];
            match self.pcm.io_bytes().writei(slice) {
                Ok(n) if n > 0 => written_frames += n,
                Ok(_) => { let _ = self.pcm.wait(Some(50)); }
                Err(err) if err.errno() == libc::EAGAIN => { let _ = self.pcm.wait(Some(50)); }
                Err(err) => {
                    self.pcm.try_recover(err, true).map_err(|e| format!("ALSA write recover failed: {e}"))?;
                }
            }
        }
        Ok(written_frames)
    }

    fn pause(&mut self) -> Result<(), String> {
        if !self.paused {
            if self.can_pause && self.pcm.state() == State::Running {
                let _ = self.pcm.pause(true);
            } else {
                let _ = self.pcm.drop();
            }
            self.paused = true;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<(), String> {
        if self.paused {
            if self.can_pause && self.pcm.state() == State::Paused {
                self.pcm.pause(false).map_err(|e| format!("ALSA resume failed: {e}"))?;
            } else if !matches!(self.pcm.state(), State::Running | State::Prepared) {
                self.pcm.prepare().map_err(|e| format!("ALSA prepare failed: {e}"))?;
            }
            self.paused = false;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        let _ = self.pcm.drop();
        self.pcm.prepare().map_err(|e| format!("ALSA flush prepare failed: {e}"))?;
        self.paused = false;
        Ok(())
    }

    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String> {
        let remaining_frames = self.pcm.delay().unwrap_or(0).max(0) as u64;
        let max_wait = Duration::from_millis((remaining_frames * 1000 / u64::from(self.sample_rate.max(1))) + 120);
        let started = Instant::now();
        while !cancel.load(Ordering::Relaxed) && started.elapsed() < max_wait {
            let delay = self.pcm.delay().unwrap_or(0);
            if delay <= 0 || !matches!(self.pcm.state(), State::Running | State::Draining) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

impl Drop for AlsaSink {
    fn drop(&mut self) {
        let _ = self.pcm.drop();
    }
}
