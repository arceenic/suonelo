use super::flac_seek::skip_id3v2;
use super::output::AudioFrames;
use lofty::config::ParseOptions;
use lofty::prelude::AudioFile as _;
use lofty::probe::Probe;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

mod flac;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_validate;
mod mp3;

pub use flac::FlacTrack;
#[cfg(target_os = "macos")]
pub use macos::ExtAudioTrack;
pub use mp3::Mp3Track;

pub enum PlayerDecoder {
    Flac(Box<FlacTrack>),
    Mp3(Box<Mp3Track>),
    #[cfg(target_os = "macos")]
    ExtAudio(Box<ExtAudioTrack>),
}

impl PlayerDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        let (mut file, file_len) = open_regular_file(path)?;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        #[cfg(target_os = "macos")]
        if ext == "wav" || ext == "m4a" {
            return Ok(Self::ExtAudio(Box::new(ExtAudioTrack::open(path, &ext)?)));
        }
        if ext == "mp3" {
            return Ok(Self::Mp3(Box::new(Mp3Track::open(file, path)?)));
        }
        if ext == "flac" || (ext.is_empty() && looks_like_flac(&mut file)?) {
            return Ok(Self::Flac(Box::new(FlacTrack::open(file, file_len)?)));
        }
        if !ext.is_empty() {
            return Err(format!(
                "Unsupported audio file extension '.{ext}' for '{}'.",
                path.display()
            ));
        }
        Ok(Self::Mp3(Box::new(Mp3Track::open(file, path)?)))
    }

    pub fn is_lossless(&self) -> bool {
        match self {
            Self::Flac(_) => true,
            Self::Mp3(_) => false,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.is_lossless(),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        match self {
            Self::Flac(f) => f.meta.info.spec.sample_rate,
            Self::Mp3(m) => m.sample_rate,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.sample_rate,
        }
    }

    pub fn channels(&self) -> u16 {
        match self {
            Self::Flac(f) => f.meta.info.spec.channels,
            Self::Mp3(m) => m.channels,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.channels,
        }
    }

    pub fn bits_per_sample(&self) -> u8 {
        match self {
            Self::Flac(f) => f.meta.info.bits_per_sample,
            Self::Mp3(_) => 16,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.bits_per_sample,
        }
    }

    pub fn total_samples(&self) -> u64 {
        match self {
            Self::Flac(f) => f.meta.info.total_samples.unwrap_or(0),
            Self::Mp3(m) => m.total_samples,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.total_samples,
        }
    }

    pub fn exact_total_samples(&self) -> Option<u64> {
        let total = match self {
            Self::Flac(f) => f.meta.info.total_samples,
            Self::Mp3(m) => m.exact_total_samples,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.exact_total_samples,
        };
        total.filter(|&frames| frames != 0)
    }

    pub fn current_sample(&self) -> u64 {
        match self {
            Self::Flac(f) => f.current_sample,
            Self::Mp3(m) => m.current_sample,
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.current_sample,
        }
    }

    pub fn seek_to_sample(&mut self, sample_index: u64) -> Result<(), String> {
        match self {
            Self::Flac(f) => f.seek_to_sample(sample_index),
            Self::Mp3(m) => m.seek_to_sample(sample_index),
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.seek_to_sample(sample_index),
        }
    }

    pub fn next_chunk(&mut self, max_frames: usize) -> Result<Option<AudioFrames<'_>>, String> {
        match self {
            Self::Flac(f) => f.next_chunk(max_frames),
            Self::Mp3(m) => m.next_chunk(max_frames),
            #[cfg(target_os = "macos")]
            Self::ExtAudio(e) => e.next_chunk(max_frames),
        }
    }
}

pub fn probe_audio_summary(path: &Path) -> Option<(u32, Option<u32>, Option<f64>)> {
    let (file, _) = open_regular_file(path).ok()?;
    let tagged = Probe::new(BufReader::new(file))
        .options(ParseOptions::new().read_cover_art(false))
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let props = tagged.properties();
    let secs = props.duration().as_secs().min(u64::from(u32::MAX)) as u32;
    Some((
        secs,
        props.bit_depth().map(u32::from),
        props.sample_rate().map(f64::from),
    ))
}

fn open_regular_file(path: &Path) -> Result<(File, u64), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot stat audio file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err("Refusing symlink, reparse point, or non-regular audio file.".into());
    }
    let file = File::open(path).map_err(|e| format!("Cannot open audio file: {e}"))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("Cannot inspect open file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&fmeta) || !fmeta.is_file() {
        return Err("Audio path changed to non-regular file.".into());
    }
    Ok((file, fmeta.len()))
}

fn looks_like_flac(file: &mut File) -> Result<bool, String> {
    let _ = skip_id3v2(file)?;
    let mut magic = [0_u8; 4];
    let matched = file.read_exact(&mut magic).is_ok() && &magic == b"fLaC";
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Audio stream rewind failed: {e}"))?;
    Ok(matched)
}

pub(super) fn f32_scale_bounds(bits: u8) -> (f32, i64, i64) {
    let shift = bits.saturating_sub(1).min(31);
    let scale = (1_u64 << shift) as f32;
    let max = (1_i64 << shift) - 1;
    let min = -(1_i64 << shift);
    (scale, min, max)
}

#[cfg(test)]
#[path = "decoder_tests.rs"]
mod tests;

#[cfg(test)]
fn f32_to_i32_exact(sample: f32, bits: u8) -> i32 {
    let (scale, min, max) = f32_scale_bounds(bits);
    ((sample * scale).round() as i64).clamp(min, max) as i32
}

#[cfg(test)]
#[path = "decoder_precision_tests.rs"]
mod precision_tests;
