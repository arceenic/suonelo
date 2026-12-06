use super::flac_seek::{
    FlacMetadata, locate_frame_for_sample, post_seek_info, read_flac_metadata, skip_id3v2,
};
use super::output::AudioFrames;
use decibri_decode::{FlacStreamDecoder, StreamSource};
use lofty::config::ParseOptions;
use lofty::prelude::AudioFile as _;
use lofty::probe::Probe;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_MP3, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub enum PlayerDecoder {
    Flac(Box<FlacTrack>),
    Mp3(Box<Mp3Track>),
}

impl PlayerDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        let (file, file_len) = open_regular_file(path)?;
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "mp3" {
            return Ok(Self::Mp3(Box::new(Mp3Track::open(file, path)?)));
        }
        if ext == "flac" || looks_like_flac(path)? {
            return Ok(Self::Flac(Box::new(FlacTrack::open(file, file_len)?)));
        }
        Ok(Self::Mp3(Box::new(Mp3Track::open(file, path)?)))
    }

    pub fn is_lossless(&self) -> bool { matches!(self, Self::Flac(_)) }
    pub fn sample_rate(&self) -> u32 { match self { Self::Flac(f) => f.meta.info.spec.sample_rate, Self::Mp3(m) => m.sample_rate } }
    pub fn channels(&self) -> u16 { match self { Self::Flac(f) => f.meta.info.spec.channels, Self::Mp3(m) => m.channels } }
    pub fn bits_per_sample(&self) -> u8 { match self { Self::Flac(f) => f.meta.info.bits_per_sample, Self::Mp3(_) => 16 } }
    pub fn total_samples(&self) -> u64 { match self { Self::Flac(f) => f.meta.info.total_samples.unwrap_or(0), Self::Mp3(m) => m.total_samples } }
    pub fn exact_total_samples(&self) -> Option<u64> { let total = match self { Self::Flac(f) => f.meta.info.total_samples, Self::Mp3(m) => m.exact_total_samples }; total.filter(|&frames| frames != 0) }
    pub fn current_sample(&self) -> u64 { match self { Self::Flac(f) => f.current_sample, Self::Mp3(m) => m.current_sample } }
    pub fn seek_to_sample(&mut self, sample_index: u64) -> Result<(), String> { match self { Self::Flac(f) => f.seek_to_sample(sample_index), Self::Mp3(m) => m.seek_to_sample(sample_index) } }
    pub fn next_chunk(&mut self, max_frames: usize) -> Result<Option<AudioFrames<'_>>, String> { match self { Self::Flac(f) => f.next_chunk(max_frames), Self::Mp3(m) => m.next_chunk(max_frames) } }
}

pub fn probe_audio_summary(path: &Path) -> Option<(u32, Option<u32>, Option<f64>)> {
    let (file, _) = open_regular_file(path).ok()?;
    let tagged = Probe::new(BufReader::new(file))
        .options(ParseOptions::new().read_cover_art(false))
        .guess_file_type().ok()?
        .read().ok()?;
    let props = tagged.properties();
    let secs = props.duration().as_secs().min(u64::from(u32::MAX)) as u32;
    Some((secs, props.bit_depth().map(u32::from), props.sample_rate().map(f64::from)))
}

fn open_regular_file(path: &Path) -> Result<(File, u64), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Cannot stat audio file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err("Refusing symlink, reparse point, or non-regular audio file.".into());
    }
    let file = File::open(path).map_err(|e| format!("Cannot open audio file: {e}"))?;
    let fmeta = file.metadata().map_err(|e| format!("Cannot inspect open file: {e}"))?;
    if crate::platform::paths::is_reparse_or_symlink(&fmeta) || !fmeta.is_file() {
        return Err("Audio path changed to non-regular file.".into());
    }
    Ok((file, fmeta.len()))
}

fn looks_like_flac(path: &Path) -> Result<bool, String> {
    let (mut file, _) = open_regular_file(path)?;
    let _ = skip_id3v2(&mut file)?;
    let mut magic = [0_u8; 4];
    Ok(file.read_exact(&mut magic).is_ok() && &magic == b"fLaC")
}

fn f32_to_i32_exact(sample: f32, bits: u8) -> i32 {
    let shift = bits.saturating_sub(1).min(31);
    let scale = (1_u64 << shift) as f32;
    let max = (1_i64 << shift) - 1;
    let min = -(1_i64 << shift);
    ((sample * scale).round() as i64).clamp(min, max) as i32
}

pub struct FlacTrack {
    file: File,
    meta: FlacMetadata,
    decoder: FlacStreamDecoder,
    pending_f32: Vec<f32>,
    pcm_i32: Vec<i32>,
    discard_frames: usize,
    current_sample: u64,
    read_buf: Vec<u8>,
    read_pos: usize,
    read_len: usize,
    eof: bool,
}

impl FlacTrack {
    fn open(mut file: File, file_len: u64) -> Result<Self, String> {
        let meta = read_flac_metadata(&mut file, file_len)?;
        let decoder = FlacStreamDecoder::frames_with_stream_info(meta.info);
        Ok(Self {
            file, meta, decoder, pending_f32: Vec::new(), pcm_i32: Vec::new(),
            discard_frames: 0, current_sample: 0, read_buf: vec![0_u8; 32_768],
            read_pos: 0, read_len: 0, eof: false,
        })
    }

    fn seek_to_sample(&mut self, target: u64) -> Result<(), String> {
        let target = target.min(self.meta.info.total_samples.unwrap_or(u64::MAX));
        self.read_pos = 0;
        self.read_len = 0;
        if target == 0 {
            self.file.seek(SeekFrom::Start(self.meta.audio_start)).map_err(|e| format!("FLAC seek error: {e}"))?;
            self.decoder = FlacStreamDecoder::frames_with_stream_info(self.meta.info);
            self.discard_frames = 0;
            self.current_sample = 0;
            self.eof = false;
            return Ok(());
        }
        let (pos, start_sample) = locate_frame_for_sample(&mut self.file, &self.meta, target)?;
        self.file.seek(SeekFrom::Start(pos)).map_err(|e| format!("FLAC seek error: {e}"))?;
        self.decoder = FlacStreamDecoder::frames_with_stream_info(post_seek_info(&self.meta.streaminfo_bytes));
        self.discard_frames = target.saturating_sub(start_sample) as usize;
        self.current_sample = target;
        self.eof = false;
        Ok(())
    }

    fn next_chunk(&mut self, max_frames: usize) -> Result<Option<AudioFrames<'_>>, String> {
        let ch = usize::from(self.meta.info.spec.channels);
        let bits = self.meta.info.bits_per_sample;
        loop {
            self.pending_f32.clear();
            let got = if self.eof {
                self.decoder.finish(&mut self.pending_f32).map_err(|e| format!("FLAC decode finish failed: {e}"))?
            } else {
                let pull_want = if self.discard_frames > 0 { self.discard_frames.min(4096) } else { max_frames };
                let n = self.decoder.pull(&mut self.pending_f32, pull_want).map_err(|e| format!("FLAC decode pull failed: {e}"))?;
                if n > 0 {
                    n
                } else {
                    if self.read_pos >= self.read_len {
                        let read = self.file.read(&mut self.read_buf).map_err(|e| format!("FLAC file read failed: {e}"))?;
                        self.read_pos = 0;
                        self.read_len = read;
                    }
                    if self.read_len == 0 {
                        self.eof = true;
                        self.decoder.finish(&mut self.pending_f32).map_err(|e| format!("FLAC decode finish failed: {e}"))?
                    } else {
                        let used = self.decoder.push(&self.read_buf[self.read_pos..self.read_len]).map_err(|e| format!("FLAC decode error: {e}"))?;
                        if used > 0 {
                            self.read_pos += used;
                            continue;
                        }
                        let drained = self.decoder.pull(&mut self.pending_f32, pull_want).map_err(|e| format!("FLAC decode pull failed: {e}"))?;
                        if drained > 0 {
                            drained
                        } else {
                            return Err("FLAC stream decoder stalled on buffered input.".into());
                        }
                    }
                }
            };
            if got == 0 { return Ok(None); }
            let skip = self.discard_frames.min(got);
            self.discard_frames -= skip;
            if skip == got { continue; }
            self.pcm_i32.clear();
            for &s in &self.pending_f32[skip * ch..] { self.pcm_i32.push(f32_to_i32_exact(s, bits)); }
            self.current_sample = self.current_sample.saturating_add((got - skip) as u64);
            return Ok(Some(AudioFrames::I32 { samples: &self.pcm_i32, bits_per_sample: bits }));
        }
    }
}

pub struct Mp3Track {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    total_samples: u64,
    exact_total_samples: Option<u64>,
    current_sample: u64,
    staged: Vec<f32>,
    staged_off: usize,
    sample_buf: Option<SampleBuffer<f32>>,
}

impl Mp3Track {
    fn open(file: File, path: &Path) -> Result<Self, String> {
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) { hint.with_extension(ext); }
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let format = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
            .map_err(|e| format!("MP3 probe failed: {e}"))?.format;
        let track = format.tracks().iter().find(|t| t.codec_params.codec == CODEC_TYPE_MP3)
            .or_else(|| format.tracks().iter().find(|t| t.codec_params.sample_rate.is_some()))
            .ok_or_else(|| "No decodable MP3 track found.".to_string())?;
        let (track_id, params) = (track.id, track.codec_params.clone());
        let sample_rate = params.sample_rate.ok_or_else(|| "MP3 sample rate unknown.".to_string())?;
        let channels = params.channels.map(|c| c.count() as u16).unwrap_or(2);
        let total_samples = params.n_frames.unwrap_or_else(|| {
            probe_audio_summary(path).map(|(s, _, _)| u64::from(s) * u64::from(sample_rate)).unwrap_or(0)
        });
        let decoder = symphonia::default::get_codecs().make(&params, &DecoderOptions::default())
            .map_err(|e| format!("MP3 decoder init failed: {e}"))?;
        Ok(Self { format, decoder, track_id, sample_rate, channels, total_samples, exact_total_samples: params.n_frames, current_sample: 0, staged: Vec::new(), staged_off: 0, sample_buf: None })
    }

    fn decode_next_packet(&mut self) -> Result<Option<(u64, usize)>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(SymphoniaError::ResetRequired) => { self.decoder.reset(); continue; }
                Err(e) => return Err(format!("MP3 demux failed: {e}")),
            };
            if packet.track_id() != self.track_id { continue; }
            let ts = packet.ts();
            match self.decoder.decode(&packet) {
                Ok(decoded) if decoded.frames() == 0 => continue,
                Ok(decoded) => {
                    let frames = decoded.frames();
                    let needed = frames * decoded.spec().channels.count();
                    let sb = self.sample_buf.get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, *decoded.spec()));
                    if sb.capacity() < needed { *sb = SampleBuffer::new(decoded.capacity() as u64, *decoded.spec()); }
                    sb.copy_interleaved_ref(decoded);
                    self.staged.clear();
                    self.staged.extend_from_slice(sb.samples());
                    self.staged_off = 0;
                    return Ok(Some((ts, frames)));
                }
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(SymphoniaError::ResetRequired) => { self.decoder.reset(); continue; }
                Err(e) => return Err(format!("MP3 decode failed: {e}")),
            }
        }
    }

    fn seek_to_sample(&mut self, target: u64) -> Result<(), String> {
        let warmup = target.saturating_sub(2304);
        self.staged.clear();
        self.staged_off = 0;
        self.decoder.reset();
        self.format.seek(SeekMode::Accurate, SeekTo::TimeStamp { ts: warmup, track_id: self.track_id })
            .map_err(|e| format!("MP3 seek failed: {e}"))?;
        if target == 0 { self.current_sample = 0; return Ok(()); }
        let ch = usize::from(self.channels);
        while let Some((ts, frames)) = self.decode_next_packet()? {
            if ts + frames as u64 > target {
                self.staged_off = ((target.saturating_sub(ts)) as usize * ch).min(self.staged.len());
                break;
            }
            self.staged.clear();
        }
        self.current_sample = target;
        Ok(())
    }

    fn next_chunk(&mut self, max_frames: usize) -> Result<Option<AudioFrames<'_>>, String> {
        let ch = usize::from(self.channels);
        if self.staged_off >= self.staged.len() && self.decode_next_packet()?.is_none() { return Ok(None); }
        let avail_frames = (self.staged.len() - self.staged_off) / ch;
        let take_frames = avail_frames.min(max_frames.max(1));
        let start = self.staged_off;
        self.staged_off += take_frames * ch;
        self.current_sample = self.current_sample.saturating_add(take_frames as u64);
        Ok(Some(AudioFrames::F32 { samples: &self.staged[start..start + take_frames * ch] }))
    }
}

#[cfg(test)]
#[path = "decoder_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "decoder_precision_tests.rs"]
mod precision_tests;
