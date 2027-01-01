use super::super::output::AudioFrames;
use super::macos_validate::validate_container;
use objc2_audio_toolbox as at;
use objc2_core_audio_types as cat;
use objc2_core_foundation::CFURL;
use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::path::Path;
use std::ptr::{NonNull, null_mut};

const PRIME_FRAMES: usize = 4_096;
/// Upper bound per single `ExtAudioFileRead` call (65,536 frames <= 512 KiB at 32-bit stereo)
/// so oversized `max_frames` arguments never trigger multi-gigabyte scratch allocations.
const MAX_READ_FRAMES: usize = 65_536;

/// Computes bounded `(req_frames, buf_bytes, mDataByteSize)` for `ExtAudioFileRead` without
/// integer overflow or silent `u32` truncation.
pub(super) fn clamped_read_frames(
    max_frames: usize,
    frame_bytes: usize,
) -> Result<(u32, usize, u32), String> {
    if frame_bytes == 0 || max_frames == 0 {
        return Ok((0, 0, 0));
    }
    let max_by_bytes = (u32::MAX as usize) / frame_bytes;
    let req_frames = u32::try_from(max_frames.min(max_by_bytes))
        .map_err(|_| "Requested frame count exceeds u32 range.".to_string())?;
    let buf_bytes = (req_frames as usize)
        .checked_mul(frame_bytes)
        .ok_or_else(|| "Requested audio buffer size overflowed.".to_string())?;
    let buf_bytes_u32 = u32::try_from(buf_bytes)
        .map_err(|_| "Requested audio buffer size exceeds Core Audio u32 limit.".to_string())?;
    Ok((req_frames, buf_bytes, buf_bytes_u32))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtCodec {
    Wav,
    Alac,
    Aac,
}

impl ExtCodec {
    fn is_lossless(self) -> bool {
        matches!(self, Self::Wav | Self::Alac)
    }

    fn matches_extension(self, ext: &str) -> bool {
        match self {
            Self::Wav => ext == "wav",
            Self::Alac | Self::Aac => ext == "m4a",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodedFormat {
    SignedIntLe { bits: u8 },
    Float32Le,
}

impl DecodedFormat {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::SignedIntLe { bits } => usize::from(bits / 8),
            Self::Float32Le => 4,
        }
    }
}

/// Native macOS `ExtAudioFile` decoder supporting bit-exact WAV (16/24/32-bit signed int),
/// ALAC (16/24/32-bit in `.m4a`), and AAC (32-bit float in `.m4a`).
pub struct ExtAudioTrack {
    raw: at::ExtAudioFileRef,
    codec: ExtCodec,
    decoded: DecodedFormat,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) bits_per_sample: u8,
    pub(super) total_samples: u64,
    pub(super) exact_total_samples: Option<u64>,
    pub(super) current_sample: u64,
    frames_read_from_file: u64,
    has_seeked: bool,
    primed_bytes: Vec<u8>,
    primed_offset: usize,
    primed_eof: bool,
    raw_buf: Vec<u8>,
    pcm_i32: Vec<i32>,
    pcm_f32: Vec<f32>,
}

// SAFETY: `ExtAudioFileRef` is exclusively owned and accessed sequentially on one thread at a time.
unsafe impl Send for ExtAudioTrack {}

impl Drop for ExtAudioTrack {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was created by `ExtAudioFileOpenURL` and is disposed once here.
            unsafe {
                let _ = at::ExtAudioFileDispose(self.raw);
            }
            self.raw = null_mut();
        }
    }
}

impl ExtAudioTrack {
    pub(super) fn open(path: &Path, ext: &str) -> Result<Self, String> {
        validate_container(path, ext)?;
        let abs_path = std::fs::canonicalize(path)
            .map_err(|e| format!("Cannot resolve audio path '{}': {e}", path.display()))?;
        let url = CFURL::from_file_path(&abs_path)
            .ok_or_else(|| format!("Cannot construct CFURL for '{}'.", abs_path.display()))?;

        let mut ext_file: at::ExtAudioFileRef = null_mut();
        // SAFETY: `url` is a valid CFURL and `ext_file` is a valid out-pointer.
        let status = unsafe { at::ExtAudioFileOpenURL(&url, NonNull::from(&mut ext_file)) };
        if status != 0 || ext_file.is_null() {
            return Err(format!(
                "ExtAudioFileOpenURL failed for '{}' (OSStatus {status}).",
                path.display()
            ));
        }

        // Construct RAII wrapper immediately so any validation failure below disposes `ext_file`.
        let mut track = Self {
            raw: ext_file,
            codec: ExtCodec::Wav,
            decoded: DecodedFormat::Float32Le,
            sample_rate: 0,
            channels: 0,
            bits_per_sample: 16,
            total_samples: 0,
            exact_total_samples: None,
            current_sample: 0,
            frames_read_from_file: 0,
            has_seeked: false,
            primed_bytes: Vec::new(),
            primed_offset: 0,
            primed_eof: false,
            raw_buf: Vec::new(),
            pcm_i32: Vec::new(),
            pcm_f32: Vec::new(),
        };

        track.configure(path, ext)?;
        track.prime(path)?;
        Ok(track)
    }

    fn configure(&mut self, path: &Path, ext: &str) -> Result<(), String> {
        let mut file_asbd = MaybeUninit::<cat::AudioStreamBasicDescription>::zeroed();
        let mut prop_size = size_of::<cat::AudioStreamBasicDescription>() as u32;
        // SAFETY: `self.raw` is valid and `file_asbd` has `prop_size` writable bytes.
        let status = unsafe {
            at::ExtAudioFileGetProperty(
                self.raw,
                at::kExtAudioFileProperty_FileDataFormat,
                NonNull::from(&mut prop_size),
                NonNull::from(&mut file_asbd).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Err(format!(
                "Failed reading file format from '{}' (OSStatus {status}).",
                path.display()
            ));
        }
        // SAFETY: `ExtAudioFileGetProperty` succeeded and populated `file_asbd`.
        let file_asbd = unsafe { file_asbd.assume_init() };

        let (codec, bit_depth) = classify_file_asbd(&file_asbd)?;
        if !codec.matches_extension(ext) {
            return Err(format!(
                "File '{}' has extension '.{ext}' but contains mismatched codec.",
                path.display()
            ));
        }
        if !file_asbd.mSampleRate.is_finite() || file_asbd.mSampleRate <= 0.0 {
            return Err(format!(
                "Invalid sample rate {} in '{}'.",
                file_asbd.mSampleRate,
                path.display()
            ));
        }
        if file_asbd.mChannelsPerFrame == 0 || file_asbd.mChannelsPerFrame > 2 {
            return Err(format!(
                "Source '{}' has {} channels; only mono (1 ch) and stereo (2 ch) are supported.",
                path.display(),
                file_asbd.mChannelsPerFrame
            ));
        }

        let mut length_frames = 0_i64;
        let mut len_size = size_of::<i64>() as u32;
        // SAFETY: `self.raw` is valid and `length_frames` is a valid stack `i64` out-parameter.
        let len_status = unsafe {
            at::ExtAudioFileGetProperty(
                self.raw,
                at::kExtAudioFileProperty_FileLengthFrames,
                NonNull::from(&mut len_size),
                NonNull::from(&mut length_frames).cast::<c_void>(),
            )
        };
        if len_status == 0 && length_frames <= 0 {
            return Err(format!("'{}' contains 0 audio frames.", path.display()));
        }
        let expected_frames =
            (len_status == 0 && length_frames > 0).then_some(length_frames as u64);

        let sample_rate = file_asbd.mSampleRate.round() as u32;
        let channels = file_asbd.mChannelsPerFrame as u16;
        let (client_asbd, decoded, bits_per_sample) =
            build_client_asbd(codec, bit_depth, sample_rate, channels, path)?;

        // SAFETY: `self.raw` is valid and `client_asbd` is readable for `size_of::<ASBD>()`.
        let status = unsafe {
            at::ExtAudioFileSetProperty(
                self.raw,
                at::kExtAudioFileProperty_ClientDataFormat,
                size_of::<cat::AudioStreamBasicDescription>() as u32,
                NonNull::from(&client_asbd).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Err(format!(
                "ExtAudioFileSetProperty(ClientDataFormat) failed for '{}' (OSStatus {status}).",
                path.display()
            ));
        }

        self.codec = codec;
        self.decoded = decoded;
        self.sample_rate = sample_rate;
        self.channels = channels;
        self.bits_per_sample = bits_per_sample;
        self.exact_total_samples = if codec.is_lossless() {
            expected_frames
        } else {
            None
        };
        self.total_samples = expected_frames.unwrap_or(0);
        Ok(())
    }

    fn prime(&mut self, path: &Path) -> Result<(), String> {
        let mut chunk = Vec::new();
        while (self.frames_read_from_file as usize) < PRIME_FRAMES {
            let frames = self.read_raw_frames(PRIME_FRAMES, &mut chunk)?;
            if frames == 0 {
                self.primed_eof = true;
                break;
            }
            self.primed_bytes.extend_from_slice(&chunk);
        }
        if self.frames_read_from_file == 0 {
            return Err(format!(
                "'{}' decoded 0 frames (corrupt or truncated file).",
                path.display()
            ));
        }
        if self.primed_eof {
            self.verify_complete_length()?;
        }
        Ok(())
    }

    pub(super) fn is_lossless(&self) -> bool {
        self.codec.is_lossless()
    }

    fn frame_byte_size(&self) -> usize {
        self.decoded.bytes_per_sample() * usize::from(self.channels)
    }

    fn read_raw_frames(&mut self, max_frames: usize, out: &mut Vec<u8>) -> Result<usize, String> {
        let frame_bytes = self.frame_byte_size();
        if frame_bytes == 0 || max_frames == 0 {
            out.clear();
            return Ok(0);
        }
        let (req_frames, buf_bytes, buf_bytes_u32) =
            clamped_read_frames(max_frames.min(MAX_READ_FRAMES), frame_bytes)?;
        if req_frames == 0 {
            out.clear();
            return Ok(0);
        }
        out.resize(buf_bytes, 0);
        let mut io_frames = req_frames;
        let mut abl = cat::AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [cat::AudioBuffer {
                mNumberChannels: u32::from(self.channels),
                mDataByteSize: buf_bytes_u32,
                mData: out.as_mut_ptr().cast::<c_void>(),
            }],
        };
        // SAFETY: `self.raw` is valid and `abl` references `out` with `buf_bytes` writable bytes.
        let status = unsafe {
            at::ExtAudioFileRead(
                self.raw,
                NonNull::from(&mut io_frames),
                NonNull::from(&mut abl),
            )
        };
        if status != 0 {
            return Err(format!("ExtAudioFileRead failed (OSStatus {status})."));
        }
        let got = io_frames as usize;
        out.truncate(got * frame_bytes);
        self.frames_read_from_file = self.frames_read_from_file.saturating_add(got as u64);
        if got == 0 && !self.has_seeked {
            self.verify_complete_length()?;
        }
        Ok(got)
    }

    fn verify_complete_length(&self) -> Result<(), String> {
        if self.codec.is_lossless()
            && let Some(expected) = self.exact_total_samples
            && self.frames_read_from_file != expected
        {
            return Err(format!(
                "Audio file appears truncated: decoded {} frames, header declared {expected} frames.",
                self.frames_read_from_file
            ));
        }
        Ok(())
    }

    pub(super) fn seek_to_sample(&mut self, sample_index: u64) -> Result<(), String> {
        let target = match self.exact_total_samples {
            Some(total) => sample_index.min(total),
            None => sample_index,
        };
        if target == 0 && !self.has_seeked && self.primed_offset <= self.primed_bytes.len() {
            self.primed_offset = 0;
            self.current_sample = 0;
            return Ok(());
        }
        let seek_frame = i64::try_from(target)
            .map_err(|_| format!("Seek frame {target} exceeds ExtAudioFile i64 range."))?;
        // SAFETY: `self.raw` is valid and `seek_frame` is non-negative and fits in `i64`.
        let status = unsafe { at::ExtAudioFileSeek(self.raw, seek_frame) };
        if status != 0 {
            return Err(format!(
                "ExtAudioFileSeek({target}) failed (OSStatus {status})."
            ));
        }
        self.has_seeked = true;
        self.current_sample = target;
        self.frames_read_from_file = target;
        self.primed_bytes.clear();
        self.primed_offset = 0;
        self.primed_eof = false;
        Ok(())
    }

    pub(super) fn next_chunk(
        &mut self,
        max_frames: usize,
    ) -> Result<Option<AudioFrames<'_>>, String> {
        let frame_bytes = self.frame_byte_size();
        if frame_bytes == 0 || max_frames == 0 {
            return Ok(None);
        }

        let got_frames = if self.primed_offset < self.primed_bytes.len() {
            let avail_bytes = self.primed_bytes.len() - self.primed_offset;
            let take_frames = (avail_bytes / frame_bytes).min(max_frames);
            let take_bytes = take_frames * frame_bytes;
            self.raw_buf.clear();
            self.raw_buf.extend_from_slice(
                &self.primed_bytes[self.primed_offset..self.primed_offset + take_bytes],
            );
            self.primed_offset += take_bytes;
            take_frames
        } else if self.primed_eof {
            return Ok(None);
        } else {
            let mut tmp = std::mem::take(&mut self.raw_buf);
            let res = self.read_raw_frames(max_frames, &mut tmp);
            self.raw_buf = tmp;
            res?
        };

        if got_frames == 0 {
            return Ok(None);
        }
        self.current_sample = self.current_sample.saturating_add(got_frames as u64);

        match self.decoded {
            DecodedFormat::SignedIntLe { bits } => {
                unpack_le_int_to_i32(&self.raw_buf, bits, &mut self.pcm_i32);
                Ok(Some(AudioFrames::I32 {
                    samples: &self.pcm_i32,
                    bits_per_sample: bits,
                }))
            }
            DecodedFormat::Float32Le => {
                self.pcm_f32.clear();
                self.pcm_f32.reserve(self.raw_buf.len() / 4);
                for &chunk in self.raw_buf.as_chunks::<4>().0 {
                    self.pcm_f32.push(f32::from_le_bytes(chunk));
                }
                Ok(Some(AudioFrames::F32 {
                    samples: &self.pcm_f32,
                }))
            }
        }
    }
}

fn unpack_le_int_to_i32(raw: &[u8], bits: u8, out: &mut Vec<i32>) {
    out.clear();
    match bits {
        16 => {
            out.reserve(raw.len() / 2);
            for &c in raw.as_chunks::<2>().0 {
                out.push(i32::from(i16::from_le_bytes(c)));
            }
        }
        24 => {
            out.reserve(raw.len() / 3);
            for &c in raw.as_chunks::<3>().0 {
                let v = i32::from(c[0]) | (i32::from(c[1]) << 8) | (i32::from(c[2]) << 16);
                out.push((v << 8) >> 8);
            }
        }
        32 => {
            out.reserve(raw.len() / 4);
            for &c in raw.as_chunks::<4>().0 {
                out.push(i32::from_le_bytes(c));
            }
        }
        _ => {}
    }
}

fn build_client_asbd(
    codec: ExtCodec,
    bit_depth: Option<u32>,
    sample_rate: u32,
    channels: u16,
    path: &Path,
) -> Result<(cat::AudioStreamBasicDescription, DecodedFormat, u8), String> {
    let ch = u32::from(channels);
    if codec.is_lossless() {
        let bits = bit_depth.ok_or_else(|| {
            format!(
                "Could not determine source bit depth for lossless file '{}'.",
                path.display()
            )
        })?;
        if !matches!(bits, 16 | 24 | 32) {
            return Err(format!(
                "Unsupported lossless integer bit depth {bits}-bit in '{}'.",
                path.display()
            ));
        }
        let bpf = (bits / 8) * ch;
        let asbd = cat::AudioStreamBasicDescription {
            mSampleRate: f64::from(sample_rate),
            mFormatID: cat::kAudioFormatLinearPCM,
            mFormatFlags: cat::kAudioFormatFlagIsSignedInteger | cat::kAudioFormatFlagIsPacked,
            mBytesPerPacket: bpf,
            mFramesPerPacket: 1,
            mBytesPerFrame: bpf,
            mChannelsPerFrame: ch,
            mBitsPerChannel: bits,
            mReserved: 0,
        };
        Ok((
            asbd,
            DecodedFormat::SignedIntLe { bits: bits as u8 },
            bits as u8,
        ))
    } else {
        let bpf = 4 * ch;
        let asbd = cat::AudioStreamBasicDescription {
            mSampleRate: f64::from(sample_rate),
            mFormatID: cat::kAudioFormatLinearPCM,
            mFormatFlags: cat::kAudioFormatFlagIsFloat | cat::kAudioFormatFlagIsPacked,
            mBytesPerPacket: bpf,
            mFramesPerPacket: 1,
            mBytesPerFrame: bpf,
            mChannelsPerFrame: ch,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        Ok((asbd, DecodedFormat::Float32Le, 16))
    }
}

fn classify_file_asbd(
    asbd: &cat::AudioStreamBasicDescription,
) -> Result<(ExtCodec, Option<u32>), String> {
    match asbd.mFormatID {
        cat::kAudioFormatLinearPCM => {
            if (asbd.mFormatFlags & cat::kAudioFormatFlagIsFloat) != 0 {
                return Err(
                    "Floating-point WAV is not supported (expected 16/24/32-bit signed integer PCM)."
                        .into(),
                );
            }
            if asbd.mBitsPerChannel == 8 {
                return Err(
                    "8-bit WAV is not supported (expected 16/24/32-bit signed integer PCM).".into(),
                );
            }
            Ok((ExtCodec::Wav, Some(asbd.mBitsPerChannel)))
        }
        cat::kAudioFormatAppleLossless => Ok((ExtCodec::Alac, decode_lossless_depth(asbd))),
        cat::kAudioFormatMPEG4AAC
        | cat::kAudioFormatMPEG4AAC_HE
        | cat::kAudioFormatMPEG4AAC_HE_V2
        | cat::kAudioFormatMPEG4AAC_LD
        | cat::kAudioFormatMPEG4AAC_ELD
        | cat::kAudioFormatMPEG4AAC_ELD_SBR
        | cat::kAudioFormatMPEG4AAC_ELD_V2 => Ok((ExtCodec::Aac, None)),
        other => Err(format!("Unsupported Core Audio codec 0x{other:08x}.")),
    }
}

fn decode_lossless_depth(asbd: &cat::AudioStreamBasicDescription) -> Option<u32> {
    match asbd.mFormatFlags {
        cat::kAppleLosslessFormatFlag_16BitSourceData => Some(16),
        cat::kAppleLosslessFormatFlag_20BitSourceData => Some(20),
        cat::kAppleLosslessFormatFlag_24BitSourceData => Some(24),
        cat::kAppleLosslessFormatFlag_32BitSourceData => Some(32),
        _ => (asbd.mBitsPerChannel > 0).then_some(asbd.mBitsPerChannel),
    }
}
