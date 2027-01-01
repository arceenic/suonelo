pub(crate) mod backend;
pub(crate) mod classify;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod measurement;
pub(super) mod owner;
pub(crate) mod watcher;
#[cfg(windows)]
mod windows;
pub(crate) use measurement::SinkMeasurement;
mod conversion;
pub(super) mod negotiation;
mod processing;

use crate::player::dto::{
    AudioDeviceDto, FormatEvidence, OutputAccess, OutputFormatScope, OutputSessionDto,
    PcmAlignment, PcmFormatDto, PcmRepresentation, SessionOutcome, SignalPathDto, SignalPathMode,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

pub const EXCLUSIVE_FALLBACK_REASON: &str =
    "This device couldn\u{2019}t open in bit-perfect mode. Playing in shared mode.";
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub const LOSSY_SHARED_REASON: &str = "MP3 playback uses shared mode.";

#[derive(Clone, Copy)]
pub enum AudioFrames<'a> {
    I32 {
        samples: &'a [i32],
        bits_per_sample: u8,
    },
    F32 {
        samples: &'a [f32],
    },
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
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub enum PcmTarget {
    S16Le,
    S24PackedLe,
    S24In32MsbLe,
    #[cfg_attr(windows, allow(dead_code))]
    S24In32LsbLe,
    S16In32MsbLe,
    S16In32LsbLe,
    S32Le,
    F32Le,
}

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
impl PcmTarget {
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::S16Le => 2,
            Self::S24PackedLe => 3,
            Self::S24In32MsbLe
            | Self::S24In32LsbLe
            | Self::S16In32MsbLe
            | Self::S16In32LsbLe
            | Self::S32Le
            | Self::F32Le => 4,
        }
    }
    pub const fn valid_bits(self) -> u8 {
        match self {
            Self::S16Le | Self::S16In32MsbLe | Self::S16In32LsbLe => 16,
            Self::S24PackedLe | Self::S24In32MsbLe | Self::S24In32LsbLe => 24,
            Self::S32Le | Self::F32Le => 32,
        }
    }
    pub const fn alignment_shift(self) -> u8 {
        match self {
            Self::S16In32MsbLe => 16,
            Self::S24In32MsbLe => 8,
            _ => 0,
        }
    }
}

/// Processing is selected by the active session, never by integer/float storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub enum GainPolicy {
    Preserve,
    Shared,
}

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub struct PcmGain<'a> {
    pub policy: GainPolicy,
    pub target: &'a AtomicU32,
}

#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
impl GainPolicy {
    pub fn with_target(self, target: &AtomicU32) -> PcmGain<'_> {
        PcmGain {
            policy: self,
            target,
        }
    }
}

mod packing;
#[cfg_attr(all(target_os = "macos", not(test)), allow(unused_imports))]
pub use packing::write_pcm_bytes;

pub trait AudioSink: Send {
    fn attach_control(&mut self, _control: Arc<super::control::ControlSignal>) {}
    fn attach_gain(&mut self, _gain: Arc<AtomicU32>) {}
    fn set_context(&mut self, _header: super::blocks::BlockHeader) {}
    fn measurement(&self) -> SinkMeasurement {
        SinkMeasurement::default()
    }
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
    /// Called on the native owner before destruction; restoration errors reach transport.
    fn close(&mut self) -> Result<(), String> {
        self.pause()
    }
    /// Processed paths may finish a bounded discontinuity envelope; exact paths bypass it.
    fn fade_out(&mut self) -> Result<(), String> {
        Ok(())
    }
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
pub type ExternalVolumePoller = Arc<dyn Fn() -> Option<f32> + Send + Sync>;

pub struct OpenedOutput {
    pub sink: Box<dyn AudioSink>,
    pub signal_path: SignalPathDto,
    pub volume_control: Option<VolumeControl>,
    pub initial_volume: Option<f32>,
    pub external_volume: Option<ExternalVolumePoller>,
}

pub fn load_volume(volume_bits: &AtomicU32) -> f32 {
    let v = f32::from_bits(volume_bits.load(Ordering::Relaxed));
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.7
    }
}

#[inline]
#[cfg_attr(all(target_os = "macos", not(test)), allow(dead_code))]
pub fn int_sample_to_f32(sample: i32, bits_per_sample: u8) -> f32 {
    let shift = bits_per_sample.saturating_sub(1).min(31);
    let inv_scale = 1.0_f32 / (1_u64 << shift) as f32;
    (sample as f32 * inv_scale).clamp(-1.0, 1.0)
}

pub fn signal_path(
    req: &OutputRequest,
    mode: SignalPathMode,
    fallback_reason: Option<String>,
) -> SignalPathDto {
    let exclusive = mode == SignalPathMode::BitPerfect;
    // Legacy sinks establish access but do not yet return verified device-format readback.
    let mode = if exclusive {
        SignalPathMode::ExclusiveUnverified
    } else {
        mode
    };
    let pcm_bitrate_kbps = req.is_lossless.then(|| {
        (u64::from(req.sample_rate) * u64::from(req.bits_per_sample) * u64::from(req.channels)
            / 1_000) as u32
    });
    SignalPathDto {
        mode,
        pcm_bitrate_kbps,
        bit_depth: req.is_lossless.then_some(u32::from(req.bits_per_sample)),
        sample_rate: Some(req.sample_rate),
        fallback_reason,
        source: Some(source_format(req)),
        session: Some(build_session(req, exclusive)),
    }
}

fn build_session(req: &OutputRequest, exclusive: bool) -> OutputSessionDto {
    static SESSION_ID: AtomicU64 = AtomicU64::new(1);
    let exact_capable = req.is_lossless && !req.is_preview && req.bits_per_sample <= 24;
    let mut processing = if exclusive {
        Vec::new()
    } else {
        vec!["shared_mixer".into(), "gain".into()]
    };
    if req.is_lossless && !exact_capable {
        processing.push("decoder_precision_unverified".into());
    }
    OutputSessionDto {
        id: SESSION_ID.fetch_add(1, Ordering::Relaxed),
        requested_device: req.device_id.clone(),
        requested_exclusive: req.bit_perfect,
        device_id: None,
        access: if exclusive {
            OutputAccess::Exclusive
        } else {
            OutputAccess::Shared
        },
        outcome: if exclusive {
            SessionOutcome::Unverified
        } else {
            SessionOutcome::Shared
        },
        accepted_format: None,
        format_scope: OutputFormatScope::ClientStream,
        shared_engine_format: None,
        physical_format: None,
        format_evidence: FormatEvidence::Unknown,
        processing,
        decoder_exact_capable: exact_capable,
        unity_gain: exclusive,
        hardware_volume_control: false,
        fallback_to_system_default: false,
    }
}

fn inferred_channel_layout(channels: u16) -> Option<Vec<String>> {
    // FLAC's channel assignments and Symphonia's interleaved mono/stereo MP3
    // decoder use this standard order; it is inferred from codec semantics.
    let labels: &[&str] = match channels {
        1 => &["front_center"],
        2 => &["front_left", "front_right"],
        3 => &["front_left", "front_right", "front_center"],
        4 => &["front_left", "front_right", "back_left", "back_right"],
        5 => &[
            "front_left",
            "front_right",
            "front_center",
            "back_left",
            "back_right",
        ],
        6 => &[
            "front_left",
            "front_right",
            "front_center",
            "lfe",
            "back_left",
            "back_right",
        ],
        7 => &[
            "front_left",
            "front_right",
            "front_center",
            "lfe",
            "back_center",
            "side_left",
            "side_right",
        ],
        8 => &[
            "front_left",
            "front_right",
            "front_center",
            "lfe",
            "back_left",
            "back_right",
            "side_left",
            "side_right",
        ],
        _ => return None,
    };
    Some(labels.iter().map(|s| (*s).to_string()).collect())
}

pub fn source_format(req: &OutputRequest) -> PcmFormatDto {
    let channel_layout = inferred_channel_layout(req.channels);
    PcmFormatDto {
        sample_rate: req.sample_rate,
        channels: req.channels,
        layout_evidence: if channel_layout.is_some() {
            FormatEvidence::Inferred
        } else {
            FormatEvidence::Unknown
        },
        channel_layout,
        valid_bits: if req.is_lossless {
            req.bits_per_sample
        } else {
            32
        },
        container_bits: 32,
        representation: if req.is_lossless {
            PcmRepresentation::SignedInteger
        } else {
            PcmRepresentation::Float
        },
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
