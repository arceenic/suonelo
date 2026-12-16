use super::callback::CallbackState;
use super::lease::HogGuard;
use super::watch::PropertyWatch;
use super::{GLOBAL, addr, ca, cat, get_prop};
use crate::player::blocks::ByteRingProducer;
use crate::player::output::{
    AudioFrames, GainPolicy, PcmTarget, int_sample_to_f32, write_pcm_bytes,
};
use objc2_audio_toolbox as at;
use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub(super) struct CoreAudioSink {
    pub(super) unit: at::AudioUnit,
    dev: ca::AudioObjectID,
    pub context: *mut CallbackState,
    pub(super) ring_tx: Option<ByteRingProducer>,
    pub(super) listeners: PropertyWatch,
    pub hog: Option<HogGuard>,
    pub client_format: cat::AudioStreamBasicDescription,
    pub client_layout_verified: bool,
    pub(super) target: PcmTarget,
    pub(super) preserve: bool,
    pub(super) staging: Vec<u8>,
    pub initialized: bool,
    pub running: bool,
    pub(super) closed: bool,
    pub(super) callbacks_stopped: Arc<AtomicBool>,
}

// SAFETY: `CoreAudioSink` uniquely owns `unit`, `ring_tx`, `context` (shared via atomics with the
// CoreAudio render thread while running), `listeners`, and `hog`, and runs exclusively on the output thread.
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
            ring_tx: None,
            listeners: PropertyWatch::new(),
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

    pub(super) fn install_state(&mut self, state: CallbackState, producer: ByteRingProducer) {
        self.staging = vec![0; state.period as usize * state.ring_stride];
        self.ring_tx = Some(producer);
        self.context = Box::into_raw(Box::new(state));
    }

    pub(super) fn install_listeners(
        &mut self,
        stream: Option<ca::AudioObjectID>,
        hog_scope: Option<ca::AudioObjectPropertyScope>,
    ) {
        let mut targets = vec![(
            self.dev,
            addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL),
        )];
        if let Some(scope) = hog_scope {
            targets.push((self.dev, addr(ca::kAudioDevicePropertyHogMode, scope)));
            targets.push((
                self.dev,
                addr(ca::kAudioDevicePropertyNominalSampleRate, GLOBAL),
            ));
        }
        if let Some(stream_id) = stream {
            targets.push((
                stream_id,
                addr(ca::kAudioStreamPropertyPhysicalFormat, GLOBAL),
            ));
        }
        self.listeners.install(&targets);
    }

    pub(super) fn state(&self) -> Result<&CallbackState, String> {
        if self.context.is_null() {
            return Err("CoreAudio callback state is not attached".into());
        }
        // SAFETY: `self.context` is initialized by `install_state` before leaving `unit::build`
        // and stays valid until `close()` uninitializes/disposes `unit` and frees `self.context`.
        Ok(unsafe { &*self.context })
    }

    pub(super) fn wait(&self, cancel: &AtomicBool) -> Result<bool, String> {
        let state = self.state()?;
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
            // SAFETY: `descriptors` is a valid 1-element stack `pollfd` array for `libc::poll`.
            unsafe {
                libc::poll(descriptors.as_mut_ptr(), 1, 1000);
            }
        }
        control.consume_readiness();
        Ok(!cancel.load(Ordering::Acquire))
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.state()?.fault.load(Ordering::Acquire) {
            return Err("CoreAudio device lost or callback format changed".into());
        }
        if self.listeners.take_dirty() {
            self.check_properties()?;
        }
        Ok(())
    }

    fn check_properties(&self) -> Result<(), String> {
        if let Some(hog) = &self.hog {
            hog.verify_current()?;
        }
        let alive: u32 = get_prop(
            self.dev,
            addr(ca::kAudioDevicePropertyDeviceIsAlive, GLOBAL),
        )?;
        if alive == 0 {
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

    pub(super) fn stage_samples(
        &mut self,
        frames: AudioFrames<'_>,
        count: usize,
        channels: usize,
        bytes: usize,
        volume: &AtomicU32,
    ) {
        if self.preserve {
            write_pcm_bytes(
                &mut self.staging[..bytes],
                frames,
                0,
                count,
                channels,
                self.target,
                GainPolicy::Preserve.with_target(volume),
            );
            return;
        }
        let total = count * channels;
        match frames {
            AudioFrames::F32 { samples } => {
                for (word, &sample) in self.staging[..bytes]
                    .chunks_exact_mut(4)
                    .zip(&samples[..total])
                {
                    word.copy_from_slice(&sample.to_le_bytes());
                }
            }
            AudioFrames::I32 {
                samples,
                bits_per_sample,
            } => {
                for (word, &sample) in self.staging[..bytes]
                    .chunks_exact_mut(4)
                    .zip(&samples[..total])
                {
                    let scaled = int_sample_to_f32(sample, bits_per_sample);
                    word.copy_from_slice(&scaled.to_le_bytes());
                }
            }
        }
    }

    pub(super) fn start_if_stopped(&mut self) -> Result<(), String> {
        if !self.running {
            // Start can partially activate callbacks even when it fails.
            self.callbacks_stopped.store(false, Ordering::Release);
            // SAFETY: `self.unit` is initialized and paused; starting resumes callbacks cleanly.
            let status = unsafe { at::AudioOutputUnitStart(self.unit) };
            if status != 0 {
                return Err(format!("CoreAudio resume start OSStatus {status}"));
            }
            self.running = true;
        }
        Ok(())
    }
}
