#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use crate::player::dto::{AudioDeviceDto, FormatEvidence, OutputAccess, PcmAlignment, PcmRepresentation, SessionOutcome, OutputSessionDto, PcmFormatDto, SignalPathDto, SignalPathMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const EXCLUSIVE_FALLBACK_REASON: &str =
    "This device couldn\u{2019}t open in bit-perfect mode. Playing in shared mode.";
pub const LOSSY_SHARED_REASON: &str = "MP3 playback uses shared mode.";

#[derive(Clone, Copy)]
pub enum AudioFrames<'a> {
    I32 { samples: &'a [i32], bits_per_sample: u8 },
    F32 { samples: &'a [f32] },
}

impl<'a> AudioFrames<'a> {
    pub fn frame_count(self, channels: usize) -> usize {
        if channels == 0 {
            return 0;
        }
        match self {
            Self::I32 { samples, .. } => samples.len() / channels,
            Self::F32 { samples } => samples.len() / channels,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub enum PcmTarget {
    S16Le,
    S24PackedLe,
    S24In32MsbLe,
    #[cfg_attr(windows, allow(dead_code))]
    S24In32LsbLe,
    F32Le,
}

impl PcmTarget {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::S16Le => 2,
            Self::S24PackedLe => 3,
            Self::S24In32MsbLe | Self::S24In32LsbLe | Self::F32Le => 4,
        }
    }
}

/// Processing is selected by the active session, never by integer/float storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GainPolicy { Preserve, Shared }

pub struct PcmGain<'a> { pub policy: GainPolicy, pub target: &'a AtomicU32 }
impl GainPolicy {
    pub fn with_target(self, target: &AtomicU32) -> PcmGain<'_> { PcmGain { policy: self, target } }
}

mod packing;
pub use packing::write_pcm_bytes;

pub trait AudioSink: Send {
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume_bits: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String>;

    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    fn flush(&mut self) -> Result<(), String>;
    fn drain(&mut self, cancel: &AtomicBool) -> Result<(), String>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputRequest {
    pub device_id: Option<String>,
    pub bit_perfect: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u8,
    pub is_lossless: bool,
    pub is_preview: bool,
}

pub type VolumeControl = Arc<dyn Fn(f32) + Send + Sync>;

pub struct OpenedOutput {
    pub sink: Box<dyn AudioSink>,
    pub signal_path: SignalPathDto,
    pub volume_control: Option<VolumeControl>,
}

pub fn load_volume(volume_bits: &AtomicU32) -> f32 {
    let v = f32::from_bits(volume_bits.load(Ordering::Relaxed));
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.7 }
}

pub fn int_sample_to_f32(sample: i32, bits_per_sample: u8) -> f32 {
    let shift = bits_per_sample.saturating_sub(1).min(30);
    let scale = (1_u32 << shift) as f32;
    (sample as f32 / scale).clamp(-1.0, 1.0)
}

pub fn signal_path(
    req: &OutputRequest,
    mode: SignalPathMode,
    fallback_reason: Option<String>,
) -> SignalPathDto {
    static SESSION_ID: AtomicU64 = AtomicU64::new(1);
    let exclusive = mode == SignalPathMode::BitPerfect;
    // Legacy sinks establish access but do not yet return verified device-format readback.
    let mode = if exclusive { SignalPathMode::ExclusiveUnverified } else { mode };
    let exact_capable = req.is_lossless && !req.is_preview && req.bits_per_sample <= 24;
    let source = source_format(req);
    let pcm_bitrate_kbps = req.is_lossless.then(||
        (u64::from(req.sample_rate) * u64::from(req.bits_per_sample) * u64::from(req.channels) / 1_000) as u32);
    SignalPathDto {
        mode, pcm_bitrate_kbps,
        bit_depth: req.is_lossless.then_some(u32::from(req.bits_per_sample)),
        sample_rate: Some(req.sample_rate), fallback_reason,
        source: Some(source),
        session: Some(OutputSessionDto {
            id: SESSION_ID.fetch_add(1, Ordering::Relaxed),
            requested_device: req.device_id.clone(), requested_exclusive: req.bit_perfect,
            device_id: None,
            access: if exclusive { OutputAccess::Exclusive } else { OutputAccess::Shared },
            outcome: if exclusive { SessionOutcome::Unverified } else { SessionOutcome::Shared },
            accepted_format: None, format_evidence: FormatEvidence::Unknown,
            processing: {
                let mut steps = if exclusive { Vec::new() } else { vec!["shared_mixer".into(), "gain".into()] };
                if req.is_lossless && !exact_capable { steps.push("decoder_precision_unverified".into()); }
                steps
            },
            decoder_exact_capable: exact_capable, unity_gain: exclusive,
        }),
    }
}

pub fn source_format(req: &OutputRequest) -> PcmFormatDto {
    PcmFormatDto {
        sample_rate: req.sample_rate, channels: req.channels,
        channel_layout: None, layout_evidence: FormatEvidence::Unknown,
        valid_bits: if req.is_lossless { req.bits_per_sample } else { 32 }, container_bits: 32,
        representation: if req.is_lossless { PcmRepresentation::SignedInteger } else { PcmRepresentation::Float },
        alignment: PcmAlignment::Lsb,
    }
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceDto>, String> {
    #[cfg(windows)]
    return windows::list_audio_devices();
    #[cfg(target_os = "macos")]
    return macos::list_audio_devices();
    #[cfg(target_os = "linux")]
    return linux::list_audio_devices();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Ok(Vec::new())
}

pub fn open_output(req: &OutputRequest) -> Result<OpenedOutput, String> {
    #[cfg(windows)]
    return windows::open_output(req);
    #[cfg(target_os = "macos")]
    return macos::open_output(req);
    #[cfg(target_os = "linux")]
    return linux::open_output(req);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = req;
        Err("Audio playback is not supported on this platform.".into())
    }
}
