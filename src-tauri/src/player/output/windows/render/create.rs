use super::super::ComGuard;
use super::{SinkMode, WasapiSink};
use crate::player::output::measurement::ContentTimeline;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{PcmTarget, VolumeControl};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use windows::Win32::Media::Audio as wa;

impl WasapiSink {
    pub(in crate::player::output::windows) fn new(
        client: wa::IAudioClient,
        mode: SinkMode,
        frames: u32,
        request: &crate::player::output::OutputRequest,
        target: PcmTarget,
        preserve: bool,
    ) -> Result<(Self, Option<VolumeControl>), String> {
        let render =
            unsafe { client.GetService::<wa::IAudioRenderClient>() }.map_err(|e| e.to_string())?;
        let clock = unsafe { client.GetService::<wa::IAudioClock>() }.ok();
        let hw_volume = if matches!(mode, SinkMode::Shared { .. }) {
            unsafe { client.GetService::<wa::ISimpleAudioVolume>() }.ok()
        } else {
            None
        };
        let mut period = 0;
        let _ = unsafe { client.GetDevicePeriod(Some(&mut period), None) };
        let period_frames = if matches!(mode, SinkMode::ExclusiveEvent { .. }) {
            frames
        } else {
            ((period.max(1) as u64 * u64::from(request.sample_rate)) / 10_000_000).max(1) as u32
        };
        let capacity = frames as usize * usize::from(request.channels);
        let mut processor = RenderProcessor::new(
            request.sample_rate,
            capacity,
            !preserve && target != PcmTarget::F32Le,
        );
        if !preserve {
            processor.discontinuity();
        }
        Ok((
            Self {
                client,
                render,
                clock,
                mode,
                buffer_frames: frames,
                period_frames,
                channels: request.channels,
                sample_rate: request.sample_rate,
                target,
                running: false,
                started: false,
                preserve,
                staging: vec![0; capacity * target.bytes_per_sample()],
                float_staging: vec![0.0; capacity],
                staged_frames: 0,
                submitted: 0,
                control: None,
                processor,
                hw_volume,
                gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
                timeline: ContentTimeline::new(8),
                timeline_valid: true,
                last_device_end: 0,
                starvation_observed: false,
                silence_tail: 0,
                underruns: 0,
                fade: vec![
                    0;
                    (request.sample_rate / 200).max(2) as usize
                        * usize::from(request.channels)
                        * target.bytes_per_sample()
                ],
                _com: ComGuard::init()?,
            },
            None,
        ))
    }
}
