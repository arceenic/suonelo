#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

use crate::player::dto::{AudioDeviceDto, SignalPathDto, SignalPathMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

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

fn encode_chunks<const N: usize, S: Copy>(dst: &mut [u8], src: &[S], mut encode: impl FnMut(S) -> [u8; N]) {
    for (slot, &sample) in dst.as_chunks_mut::<N>().0.iter_mut().zip(src) {
        *slot = encode(sample);
    }
}

pub fn write_pcm_bytes(
    dst: &mut [u8],
    frames: AudioFrames<'_>,
    start_frame: usize,
    take_frames: usize,
    channels: usize,
    target: PcmTarget,
    volume_bits: &AtomicU32,
) {
    let start = start_frame * channels;
    let end = start + take_frames * channels;
    let stride = target.bytes_per_sample();
    debug_assert!(dst.len() >= (end - start) * stride);
    match (frames, target) {
        (AudioFrames::I32 { samples, bits_per_sample }, PcmTarget::S16Le) => {
            let shift = 16_u8.saturating_sub(bits_per_sample);
            encode_chunks(dst, &samples[start..end], |s| ((s << shift) as i16).to_le_bytes());
        }
        (AudioFrames::I32 { samples, bits_per_sample }, PcmTarget::S24PackedLe) => {
            let shift = 24_u8.saturating_sub(bits_per_sample);
            encode_chunks(dst, &samples[start..end], |s| { let b = (s << shift).to_le_bytes(); [b[0], b[1], b[2]] });
        }
        (AudioFrames::I32 { samples, bits_per_sample }, PcmTarget::S24In32MsbLe) => {
            let shift = 32_u8.saturating_sub(bits_per_sample);
            encode_chunks(dst, &samples[start..end], |s| (s << shift).to_le_bytes());
        }
        (AudioFrames::I32 { samples, .. }, PcmTarget::S24In32LsbLe) => {
            encode_chunks(dst, &samples[start..end], i32::to_le_bytes);
        }
        (AudioFrames::I32 { samples, bits_per_sample }, PcmTarget::F32Le) => {
            let vol = load_volume(volume_bits);
            encode_chunks(dst, &samples[start..end], |s| (int_sample_to_f32(s, bits_per_sample) * vol).to_le_bytes());
        }
        (AudioFrames::F32 { samples }, PcmTarget::F32Le) => {
            let vol = load_volume(volume_bits);
            encode_chunks(dst, &samples[start..end], |s| (s * vol).clamp(-1.0, 1.0).to_le_bytes());
        }
        (AudioFrames::F32 { samples }, PcmTarget::S16Le) => {
            let vol = load_volume(volume_bits);
            encode_chunks(dst, &samples[start..end], |s| (((s * vol).clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        (AudioFrames::F32 { samples }, PcmTarget::S24In32MsbLe) => {
            let vol = load_volume(volume_bits);
            encode_chunks(dst, &samples[start..end], |s| (((s * vol).clamp(-1.0, 1.0) * 2_147_483_647.0).round() as i32).to_le_bytes());
        }
        (AudioFrames::F32 { .. }, _) => dst[..(end - start) * stride].fill(0),
    }
}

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
    let (pcm_bitrate_kbps, bit_depth) = if req.is_lossless && !req.is_preview {
        let kbps = u64::from(req.sample_rate)
            * u64::from(req.bits_per_sample)
            * u64::from(req.channels)
            / 1_000;
        (Some(kbps as u32), Some(u32::from(req.bits_per_sample)))
    } else {
        (None, None)
    };
    SignalPathDto { mode, pcm_bitrate_kbps, bit_depth, sample_rate: Some(req.sample_rate), fallback_reason }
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
