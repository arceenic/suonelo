use super::super::output::AudioFrames;
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_MP3, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub struct Mp3Track {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) total_samples: u64,
    pub(super) exact_total_samples: Option<u64>,
    pub(super) current_sample: u64,
    sample_buf: Option<SampleBuffer<f32>>,
    sample_len: usize,
    sample_off: usize,
}

fn open_format(file: File, path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map(|probed| probed.format)
        .map_err(|e| format!("MP3 probe failed: {e}"))
}

impl Mp3Track {
    pub(super) fn open(file: File, path: &Path) -> Result<Self, String> {
        let format = open_format(file, path)?;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec == CODEC_TYPE_MP3)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.sample_rate.is_some())
            })
            .ok_or_else(|| "No decodable MP3 track found.".to_string())?;
        let (track_id, params) = (track.id, track.codec_params.clone());
        let sample_rate = params
            .sample_rate
            .ok_or_else(|| "MP3 sample rate unknown.".to_string())?;
        let channels = params.channels.map(|c| c.count() as u16).unwrap_or(2);
        let total_samples = params.n_frames.unwrap_or_else(|| {
            super::probe_audio_summary(path)
                .map(|(s, _, _)| u64::from(s) * u64::from(sample_rate))
                .unwrap_or(0)
        });
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("MP3 decoder init failed: {e}"))?;
        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            total_samples,
            exact_total_samples: params.n_frames,
            current_sample: 0,
            sample_buf: None,
            sample_len: 0,
            sample_off: 0,
        })
    }

    fn decode_next_packet(&mut self) -> Result<Option<(u64, usize)>, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(format!("MP3 demux failed: {e}")),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let ts = packet.ts();
            match self.decoder.decode(&packet) {
                Ok(decoded) if decoded.frames() == 0 => continue,
                Ok(decoded) => {
                    let frames = decoded.frames();
                    let needed = frames * decoded.spec().channels.count();
                    let sb = self.sample_buf.get_or_insert_with(|| {
                        SampleBuffer::new(decoded.capacity() as u64, *decoded.spec())
                    });
                    if sb.capacity() < needed {
                        *sb = SampleBuffer::new(decoded.capacity() as u64, *decoded.spec());
                    }
                    sb.copy_interleaved_ref(decoded);
                    self.sample_len = sb.samples().len();
                    self.sample_off = 0;
                    return Ok(Some((ts, frames)));
                }
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(format!("MP3 decode failed: {e}")),
            }
        }
    }

    pub(super) fn seek_to_sample(&mut self, target: u64) -> Result<(), String> {
        let warmup = target.saturating_sub(2304);
        self.sample_len = 0;
        self.sample_off = 0;
        self.decoder.reset();
        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts: warmup,
                    track_id: self.track_id,
                },
            )
            .map_err(|e| format!("MP3 seek failed: {e}"))?;
        if target == 0 {
            self.current_sample = 0;
            return Ok(());
        }
        let ch = usize::from(self.channels);
        while let Some((ts, frames)) = self.decode_next_packet()? {
            if ts + frames as u64 > target {
                self.sample_off = ((target.saturating_sub(ts)) as usize * ch).min(self.sample_len);
                break;
            }
            self.sample_len = 0;
            self.sample_off = 0;
        }
        self.current_sample = target;
        Ok(())
    }

    pub(super) fn next_chunk(
        &mut self,
        max_frames: usize,
    ) -> Result<Option<AudioFrames<'_>>, String> {
        let ch = usize::from(self.channels);
        if self.sample_off >= self.sample_len && self.decode_next_packet()?.is_none() {
            return Ok(None);
        }
        let samples = self
            .sample_buf
            .as_ref()
            .ok_or_else(|| "MP3 sample buffer uninitialized.".to_string())?
            .samples();
        let avail_frames = (self.sample_len - self.sample_off) / ch;
        let take_frames = avail_frames.min(max_frames.max(1));
        let start = self.sample_off;
        self.sample_off += take_frames * ch;
        self.current_sample = self.current_sample.saturating_add(take_frames as u64);
        Ok(Some(AudioFrames::F32 {
            samples: &samples[start..start + take_frames * ch],
        }))
    }
}
