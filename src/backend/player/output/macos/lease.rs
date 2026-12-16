use super::{GLOBAL, OUTPUT, addr, ca, cat, get_prop, get_prop_vec, hog_scope, set_prop};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) struct HogGuard {
    pub dev: ca::AudioObjectID,
    scope: ca::AudioObjectPropertyScope,
    original_rate: f64,
    pub(super) original_streams: Vec<(ca::AudioObjectID, cat::AudioStreamBasicDescription)>,
    pub(super) dirty: bool,
    released: bool,
    pub(super) active: Option<(ca::AudioObjectID, cat::AudioStreamBasicDescription)>,
    // Shared by owner code only, including failed validation before the sink
    // receives this guard. The render callback never accesses this evidence.
    pub(super) callbacks_stopped: Arc<AtomicBool>,
}

pub(super) fn equal(
    a: &cat::AudioStreamBasicDescription,
    b: &cat::AudioStreamBasicDescription,
) -> bool {
    (a.mSampleRate - b.mSampleRate).abs() < 0.5
        && a.mFormatID == b.mFormatID
        && a.mFormatFlags == b.mFormatFlags
        && a.mBytesPerPacket == b.mBytesPerPacket
        && a.mFramesPerPacket == b.mFramesPerPacket
        && a.mBytesPerFrame == b.mBytesPerFrame
        && a.mChannelsPerFrame == b.mChannelsPerFrame
        && a.mBitsPerChannel == b.mBitsPerChannel
}

pub(super) fn await_readback(mut matches: impl FnMut() -> bool, stage: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if matches() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("CoreAudio {stage} readback timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn current_pid() -> libc::pid_t {
    // SAFETY: `libc::getpid()` is always safe to call and returns the current process ID.
    unsafe { libc::getpid() }
}

impl HogGuard {
    pub(super) fn acquire(
        dev: ca::AudioObjectID,
        callbacks_stopped: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let scope = hog_scope(dev).ok_or("CoreAudio hog mode is unavailable")?;
        let pid = current_pid();
        let owner = get_prop::<libc::pid_t>(dev, addr(ca::kAudioDevicePropertyHogMode, scope))?;
        if owner != -1 && owner != pid {
            return Err(format!("CoreAudio hog owned by PID {owner}"));
        }
        let mut guard = Self {
            dev,
            scope,
            original_rate: 0.0,
            original_streams: Vec::new(),
            dirty: false,
            released: false,
            active: None,
            callbacks_stopped,
        };
        let status = set_prop(dev, addr(ca::kAudioDevicePropertyHogMode, scope), &pid);
        if status != 0 {
            return Err(format!("CoreAudio hog set OSStatus {status}"));
        }
        guard.verify_owner()?;
        // Capture under ownership, before the first rate/physical mutation, so a
        // competing client cannot change the state between capture and the lease.
        guard.original_rate =
            get_prop(dev, addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL))?;
        let ids =
            get_prop_vec::<ca::AudioObjectID>(dev, addr(ca::kAudioDevicePropertyStreams, OUTPUT))?;
        guard.original_streams = ids
            .into_iter()
            .map(|id| {
                get_prop(id, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL))
                    .map(|format| (id, format))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(guard)
    }

    pub(super) fn scope(&self) -> ca::AudioObjectPropertyScope {
        self.scope
    }

    pub(super) fn verify_owner(&self) -> Result<(), String> {
        let actual: libc::pid_t =
            get_prop(self.dev, addr(ca::kAudioDevicePropertyHogMode, self.scope))?;
        if actual != current_pid() {
            return Err(format!("CoreAudio hog ownership lost to PID {actual}"));
        }
        Ok(())
    }

    pub(super) fn verify_current(&self) -> Result<(), String> {
        self.verify_owner()?;
        if let Some((stream, expected)) = &self.active {
            let actual = get_prop(
                *stream,
                addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL),
            )?;
            if !equal(&actual, expected) {
                return Err(format!(
                    "CoreAudio physical stream {stream} changed during playback"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn release(&mut self) -> Result<(), String> {
        if self.released {
            return Ok(());
        }
        self.require_stopped_callbacks()?;
        if let Err(error) = self.verify_owner() {
            self.released = true;
            return Err(error);
        }
        let result = self.restore();
        let status = set_prop(
            self.dev,
            addr(ca::kAudioDevicePropertyHogMode, self.scope),
            &(-1 as libc::pid_t),
        );
        self.released = true;
        let released =
            get_prop::<libc::pid_t>(self.dev, addr(ca::kAudioDevicePropertyHogMode, self.scope))?
                == -1;
        if status != 0 || !released {
            return Err(format!(
                "{}; CoreAudio hog release OSStatus {status}, released={released}",
                result.err().unwrap_or_default()
            ));
        }
        result
    }

    pub(super) fn restore(&mut self) -> Result<(), String> {
        self.require_stopped_callbacks()?;
        if !self.dirty {
            return Ok(());
        }
        let mut failures = Vec::new();
        let rate_status = set_prop(
            self.dev,
            addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
            &self.original_rate,
        );
        if rate_status != 0 {
            failures.push(format!("nominal rate restore OSStatus {rate_status}"));
        }
        for (id, original) in &self.original_streams {
            let status = set_prop(
                *id,
                addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL),
                original,
            );
            if status != 0 {
                failures.push(format!("stream {id} restore OSStatus {status}"));
            }
        }
        if let Err(error) = await_readback(
            || {
                get_prop::<f64>(
                    self.dev,
                    addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
                )
                .is_ok_and(|r| (r - self.original_rate).abs() < 0.5)
                    && self.original_streams.iter().all(|(id, fmt)| {
                        get_prop(*id, addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL))
                            .is_ok_and(|actual| equal(&actual, fmt))
                    })
            },
            "original rate/physical formats restore",
        ) {
            failures.push(error);
        }
        self.verify_owner()?;
        if failures.is_empty() {
            self.dirty = false;
            self.active = None;
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }

    fn require_stopped_callbacks(&self) -> Result<(), String> {
        if self.callbacks_stopped.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err("CoreAudio callback stop is unconfirmed; rate/format restoration and hog release were suppressed for safety.".into())
        }
    }
}

impl Drop for HogGuard {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            eprintln!("CoreAudio release: {error}");
        }
    }
}
