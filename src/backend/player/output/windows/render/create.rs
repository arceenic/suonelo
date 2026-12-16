use super::super::ComGuard;
use super::{SinkMode, WasapiSink};
use crate::player::output::measurement::ContentTimeline;
use crate::player::output::processing::RenderProcessor;
use crate::player::output::{PcmTarget, VolumeControl};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use windows::Win32::Media::Audio as wa;

type SinkServices = (
    wa::IAudioRenderClient,
    Option<wa::IAudioClock>,
    Option<wa::ISimpleAudioVolume>,
);

fn acquire_services(client: &wa::IAudioClient, mode: &SinkMode) -> Result<SinkServices, String> {
    // SAFETY: `client` is an initialized `IAudioClient`; COM interfaces stay valid for its lifetime.
    let render =
        unsafe { client.GetService::<wa::IAudioRenderClient>() }.map_err(|e| e.to_string())?;
    // SAFETY: `IAudioClock` is optional on virtual drivers; failure is handled via `Option`.
    let clock = unsafe { client.GetService::<wa::IAudioClock>() }.ok();
    let hw_volume = if matches!(mode, SinkMode::Shared { .. }) {
        // SAFETY: `ISimpleAudioVolume` is valid for shared-mode sessions.
        unsafe { client.GetService::<wa::ISimpleAudioVolume>() }.ok()
    } else {
        None
    };
    Ok((render, clock, hw_volume))
}

impl WasapiSink {
    pub(in crate::player::output::windows) fn new(
        client: wa::IAudioClient,
        mode: SinkMode,
        frames: u32,
        request: &crate::player::output::OutputRequest,
        target: PcmTarget,
        preserve: bool,
    ) -> Result<(Self, Option<VolumeControl>), String> {
        let (render, clock, hw_volume) = acquire_services(&client, &mode)?;
        let period_frames = compute_period_frames(&client, &mode, frames, request.sample_rate);
        let capacity = frames as usize * usize::from(request.channels);
        let mut processor = RenderProcessor::new(
            request.sample_rate,
            capacity,
            !preserve && target != PcmTarget::F32Le,
        );
        if !preserve {
            processor.discontinuity();
        }
        let fade_frames = (request.sample_rate / 200).max(2) as usize;
        let fade_len = fade_frames * usize::from(request.channels) * target.bytes_per_sample();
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
                last_hw_gain_bits: None,
                gain: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
                timeline: ContentTimeline::new(8),
                timeline_valid: true,
                last_device_end: 0,
                starvation_observed: false,
                silence_tail: 0,
                underruns: 0,
                fade: vec![0; fade_len],
                _com: ComGuard::init()?,
            },
            None,
        ))
    }
}

fn compute_period_frames(
    client: &wa::IAudioClient,
    mode: &SinkMode,
    frames: u32,
    sample_rate: u32,
) -> u32 {
    if matches!(mode, SinkMode::ExclusiveEvent { .. }) {
        return frames;
    }
    let mut period = 0_i64;
    // SAFETY: `period` is a valid stack destination; defaults to 0 if unavailable.
    let _ = unsafe { client.GetDevicePeriod(Some(&mut period), None) };
    ((u128::from(period.max(1) as u64) * u128::from(sample_rate)) / 10_000_000)
        .max(1)
        .min(u128::from(u32::MAX)) as u32
}
