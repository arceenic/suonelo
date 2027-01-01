use super::super::flac_seek::{
    FlacMetadata, ProbeScratch, locate_frame_for_sample, post_seek_info, read_flac_metadata,
};
use super::super::output::AudioFrames;
use decibri_decode::{FlacStreamDecoder, StreamSource};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub struct FlacTrack {
    file: File,
    pub(super) meta: FlacMetadata,
    decoder: FlacStreamDecoder,
    pending_f32: Vec<f32>,
    pcm_i32: Vec<i32>,
    seek_scratch: ProbeScratch,
    discard_frames: usize,
    pub(super) current_sample: u64,
    read_buf: Vec<u8>,
    read_pos: usize,
    read_len: usize,
    eof: bool,
    has_seeked: bool,
}

impl FlacTrack {
    pub(super) fn open(mut file: File, file_len: u64) -> Result<Self, String> {
        let meta = read_flac_metadata(&mut file, file_len)?;
        if file_len <= meta.audio_start {
            return Err("FLAC file contains no audio frames (corrupt or truncated).".into());
        }
        let decoder = FlacStreamDecoder::frames_with_stream_info(meta.info);
        Ok(Self {
            file,
            meta,
            decoder,
            pending_f32: Vec::new(),
            pcm_i32: Vec::new(),
            seek_scratch: ProbeScratch::default(),
            discard_frames: 0,
            current_sample: 0,
            read_buf: vec![0_u8; 32_768],
            read_pos: 0,
            read_len: 0,
            eof: false,
            has_seeked: false,
        })
    }

    pub(super) fn seek_to_sample(&mut self, target: u64) -> Result<(), String> {
        let target = target.min(self.meta.info.total_samples.unwrap_or(u64::MAX));
        self.read_pos = 0;
        self.read_len = 0;
        if target == 0 {
            self.file
                .seek(SeekFrom::Start(self.meta.audio_start))
                .map_err(|e| format!("FLAC seek error: {e}"))?;
            self.decoder = FlacStreamDecoder::frames_with_stream_info(self.meta.info);
            self.discard_frames = 0;
            self.current_sample = 0;
            self.eof = false;
            self.has_seeked = true;
            return Ok(());
        }
        let (pos, start_sample) =
            locate_frame_for_sample(&mut self.file, &self.meta, target, &mut self.seek_scratch)?;
        self.file
            .seek(SeekFrom::Start(pos))
            .map_err(|e| format!("FLAC seek error: {e}"))?;
        self.decoder =
            FlacStreamDecoder::frames_with_stream_info(post_seek_info(&self.meta.streaminfo_bytes));
        self.discard_frames = target.saturating_sub(start_sample) as usize;
        self.current_sample = target;
        self.eof = false;
        self.has_seeked = true;
        Ok(())
    }

    fn pull_or_refill(&mut self, max_frames: usize) -> Result<Option<usize>, String> {
        if self.eof {
            let n = self
                .decoder
                .finish(&mut self.pending_f32)
                .map_err(|e| format!("FLAC decode finish failed: {e}"))?;
            return Ok(Some(n));
        }
        let pull_want = if self.discard_frames > 0 {
            self.discard_frames.min(4096)
        } else {
            max_frames
        };
        let n = self
            .decoder
            .pull(&mut self.pending_f32, pull_want)
            .map_err(|e| format!("FLAC decode pull failed: {e}"))?;
        if n > 0 {
            return Ok(Some(n));
        }
        if self.read_pos >= self.read_len {
            self.read_pos = 0;
            self.read_len = self
                .file
                .read(&mut self.read_buf)
                .map_err(|e| format!("FLAC file read failed: {e}"))?;
        }
        if self.read_len == 0 {
            self.eof = true;
            let n = self
                .decoder
                .finish(&mut self.pending_f32)
                .map_err(|e| format!("FLAC decode finish failed: {e}"))?;
            return Ok(Some(n));
        }
        let used = self
            .decoder
            .push(&self.read_buf[self.read_pos..self.read_len])
            .map_err(|e| format!("FLAC decode error: {e}"))?;
        if used > 0 {
            self.read_pos += used;
            return Ok(None);
        }
        let drained = self
            .decoder
            .pull(&mut self.pending_f32, pull_want)
            .map_err(|e| format!("FLAC decode pull failed: {e}"))?;
        if drained > 0 {
            Ok(Some(drained))
        } else {
            Err("FLAC stream decoder stalled on buffered input.".into())
        }
    }

    pub(super) fn next_chunk(
        &mut self,
        max_frames: usize,
    ) -> Result<Option<AudioFrames<'_>>, String> {
        let ch = usize::from(self.meta.info.spec.channels);
        let bits = self.meta.info.bits_per_sample;
        let (scale, min, max) = super::f32_scale_bounds(bits);
        loop {
            self.pending_f32.clear();
            let Some(got) = self.pull_or_refill(max_frames)? else {
                continue;
            };
            if got == 0 {
                if !self.has_seeked {
                    if self.current_sample == 0 {
                        return Err(
                            "FLAC file decoded 0 audio frames (corrupt or truncated).".into()
                        );
                    }
                    if let Some(expected) = self.meta.info.total_samples.filter(|&n| n > 0)
                        && self.current_sample != expected
                    {
                        return Err(format!(
                            "FLAC file appears truncated: decoded {} frames, expected {expected}.",
                            self.current_sample
                        ));
                    }
                }
                return Ok(None);
            }
            let skip = self.discard_frames.min(got);
            self.discard_frames -= skip;
            if skip == got {
                continue;
            }
            self.pcm_i32.clear();
            self.pcm_i32.extend(
                self.pending_f32[skip * ch..]
                    .iter()
                    .map(|&s| ((s * scale).round() as i64).clamp(min, max) as i32),
            );
            self.current_sample = self.current_sample.saturating_add((got - skip) as u64);
            return Ok(Some(AudioFrames::I32 {
                samples: &self.pcm_i32,
                bits_per_sample: bits,
            }));
        }
    }
}
