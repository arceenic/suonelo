use std::io::Read;

use md5::{Digest, Md5};

use super::super::MediaError;
use super::crc::crc8;
use super::subframe_dec::{FrameErr, decode_frame_payload};
use super::{
    MAX_SAMPLES, READ_BUFFER_BYTES, STREAMINFO_SIZE, Work, invalid, io_error,
    parse_streaminfo_prefix,
};

const MAX_PRESERVED_METADATA: usize = 32 * 1024 * 1024;
const INITIAL_STREAM_CAP: usize = 256 * 1024;
const MIN_REFILL_AVAIL: usize = 64 * 1024;
const MAX_FRAME_CAP: usize = 4 * 1024 * 1024;
const SAMPLE_RATE_TABLE: [u32; 12] = [
    0, 88_200, 176_400, 192_000, 8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StreamInfo {
    pub(super) max_block_size: u16,
    pub(super) sample_rate: u32,
    pub(super) channels: u8,
    pub(super) bits_per_sample: u8,
    pub(super) total_samples: Option<u64>,
    pub(super) md5: Option<[u8; 16]>,
}

impl StreamInfo {
    pub(super) fn from_block(block: &[u8]) -> Result<Self, &'static str> {
        if block.len() != 34 {
            return Err("The FLAC STREAMINFO length is invalid.");
        }
        let min_block_size = u16::from_be_bytes([block[0], block[1]]);
        let max_block_size = u16::from_be_bytes([block[2], block[3]]);
        let min_frame_size = u32::from_be_bytes([0, block[4], block[5], block[6]]);
        let max_frame_size = u32::from_be_bytes([0, block[7], block[8], block[9]]);
        if min_block_size == 0 || max_block_size < min_block_size {
            return Err("The FLAC STREAMINFO block size bounds are invalid.");
        }
        if min_frame_size > 0 && max_frame_size > 0 && min_frame_size > max_frame_size {
            return Err("The FLAC STREAMINFO frame size bounds are invalid.");
        }
        let props = u64::from_be_bytes(block[10..18].try_into().expect("8-byte STREAMINFO props"));
        let sample_rate = (props >> 44) as u32;
        let channels = ((props >> 41) & 0x07) as u8 + 1;
        let bits_per_sample = ((props >> 36) & 0x1f) as u8 + 1;
        let raw_samples = props & MAX_SAMPLES;
        if sample_rate == 0 || bits_per_sample < 4 {
            return Err("The FLAC STREAMINFO stream properties are invalid.");
        }
        let md5: [u8; 16] = block[18..34].try_into().expect("16-byte STREAMINFO MD5");
        Ok(Self {
            max_block_size,
            sample_rate,
            channels,
            bits_per_sample,
            total_samples: (raw_samples != 0).then_some(raw_samples),
            md5: (md5 != [0; 16]).then_some(md5),
        })
    }
}

pub(super) struct MetadataBlock {
    pub(super) kind: u8,
    pub(super) data: Vec<u8>,
}

struct FrameHeader {
    header_len: usize,
    block_size: usize,
    assignment: u8,
}

pub(super) struct FlacReader<R: Read> {
    reader: R,
    info: StreamInfo,
    buf: Vec<u8>,
    pos: usize,
    valid: usize,
    eof: bool,
    verification: bool,
}

impl<R: Read> FlacReader<R> {
    pub(super) fn open(
        mut reader: R,
        keep_metadata: bool,
        verification: bool,
        work: &Work<'_>,
    ) -> Result<(Self, [u8; STREAMINFO_SIZE], StreamInfo, Vec<MetadataBlock>), MediaError> {
        let mut prefix = [0u8; STREAMINFO_SIZE];
        reader
            .read_exact(&mut prefix)
            .map_err(|e| io_error(e, verification))?;
        let info = parse_streaminfo_prefix(&prefix, verification)?;
        let metadata = read_metadata_blocks(
            &mut reader,
            (prefix[4] & 0x80) != 0,
            keep_metadata,
            work,
            verification,
        )?;
        Ok((
            Self {
                reader,
                info,
                buf: vec![0u8; INITIAL_STREAM_CAP],
                pos: 0,
                valid: 0,
                eof: false,
                verification,
            },
            prefix,
            info,
            metadata,
        ))
    }

    pub(super) fn read_frame(
        &mut self,
        ch_bufs: &mut [Vec<i32>],
        work: &Work<'_>,
    ) -> Result<Option<usize>, MediaError> {
        work.check()?;
        loop {
            if self.valid - self.pos < MIN_REFILL_AVAIL && !self.eof {
                self.refill()?;
            }
            if self.pos == self.valid && self.eof {
                return Ok(None);
            }
            let slice = &self.buf[self.pos..self.valid];
            let res = parse_frame_header(slice, &self.info).and_then(|hdr| {
                decode_frame_payload(
                    slice,
                    hdr.header_len,
                    hdr.block_size,
                    hdr.assignment,
                    usize::from(self.info.channels),
                    u32::from(self.info.bits_per_sample),
                    ch_bufs,
                )
                .map(|consumed| (consumed, hdr.block_size))
            });
            match res {
                Ok((consumed, block_size)) => {
                    self.pos += consumed;
                    return Ok(Some(block_size));
                }
                Err(FrameErr::Invalid(msg)) => return Err(invalid(self.verification, msg)),
                Err(FrameErr::NeedMore) => {
                    if self.eof || !self.grow_and_refill()? {
                        return Err(invalid(self.verification, "The FLAC stream is truncated."));
                    }
                }
            }
        }
    }

    fn refill(&mut self) -> Result<(), MediaError> {
        let unread = self.valid - self.pos;
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.valid, 0);
            self.pos = 0;
            self.valid = unread;
        }
        while self.valid < self.buf.len() {
            let n = self
                .reader
                .read(&mut self.buf[self.valid..])
                .map_err(MediaError::disk)?;
            if n == 0 {
                self.eof = true;
                break;
            }
            self.valid += n;
        }
        Ok(())
    }

    fn grow_and_refill(&mut self) -> Result<bool, MediaError> {
        let unread = self.valid - self.pos;
        if self.pos > 0 {
            self.buf.copy_within(self.pos..self.valid, 0);
            self.pos = 0;
            self.valid = unread;
        }
        if self.valid == self.buf.len() {
            if self.buf.len() >= MAX_FRAME_CAP {
                return Err(invalid(
                    self.verification,
                    "The FLAC frame exceeds the maximum supported size.",
                ));
            }
            let next_len = (self.buf.len() * 2).min(MAX_FRAME_CAP);
            self.buf.resize(next_len, 0);
        }
        let before = self.valid;
        while self.valid < self.buf.len() {
            let n = self
                .reader
                .read(&mut self.buf[self.valid..])
                .map_err(MediaError::disk)?;
            if n == 0 {
                self.eof = true;
                break;
            }
            self.valid += n;
        }
        Ok(self.valid > before)
    }
}

fn read_metadata_blocks<R: Read>(
    reader: &mut R,
    mut last: bool,
    keep_metadata: bool,
    work: &Work<'_>,
    verification: bool,
) -> Result<Vec<MetadataBlock>, MediaError> {
    let mut blocks = Vec::new();
    let mut kept_bytes = 0usize;
    let mut scratch = vec![0u8; READ_BUFFER_BYTES];
    while !last {
        work.check()?;
        let mut hdr = [0u8; 4];
        reader
            .read_exact(&mut hdr)
            .map_err(|e| io_error(e, verification))?;
        last = (hdr[0] & 0x80) != 0;
        let kind = hdr[0] & 0x7f;
        let len = ((hdr[1] as usize) << 16) | ((hdr[2] as usize) << 8) | (hdr[3] as usize);
        if kind == 0 || kind == 127 {
            return Err(invalid(
                verification,
                "The FLAC metadata block header is invalid.",
            ));
        }
        let keep = keep_metadata && matches!(kind, 2 | 4 | 5 | 6);
        if keep {
            kept_bytes = kept_bytes.saturating_add(len);
            if kept_bytes > MAX_PRESERVED_METADATA {
                return Err(invalid(verification, "FLAC metadata exceeds maximum size."));
            }
        }
        let mut data = if keep {
            Vec::with_capacity(len)
        } else {
            Vec::new()
        };
        let mut left = len;
        while left > 0 {
            work.check()?;
            let n = left.min(scratch.len());
            reader
                .read_exact(&mut scratch[..n])
                .map_err(|e| io_error(e, verification))?;
            if keep {
                data.extend_from_slice(&scratch[..n]);
            }
            left -= n;
        }
        if keep {
            blocks.push(MetadataBlock { kind, data });
        }
    }
    Ok(blocks)
}

fn read_coded_number(data: &[u8], pos: &mut usize) -> Result<u64, FrameErr> {
    let Some(&b0) = data.get(*pos) else {
        return Err(FrameErr::NeedMore);
    };
    *pos += 1;
    if b0 < 0x80 {
        return Ok(u64::from(b0));
    }
    let ones = b0.leading_ones() as usize;
    if !(2..=7).contains(&ones) {
        return Err(FrameErr::Invalid("The FLAC coded frame number is invalid."));
    }
    if data.len() < *pos + (ones - 1) {
        return Err(FrameErr::NeedMore);
    }
    let mut val = u64::from(b0 & (0x7f >> ones));
    for _ in 1..ones {
        let b = data[*pos];
        *pos += 1;
        if (b & 0xc0) != 0x80 {
            return Err(FrameErr::Invalid("The FLAC coded frame number is invalid."));
        }
        val = (val << 6) | u64::from(b & 0x3f);
    }
    Ok(val)
}

fn parse_block_size(bs_code: u8, data: &[u8], pos: &mut usize) -> Result<usize, FrameErr> {
    match bs_code {
        1 => Ok(192),
        2..=5 => Ok(576usize << (bs_code - 2)),
        6 => {
            let Some(&b) = data.get(*pos) else {
                return Err(FrameErr::NeedMore);
            };
            *pos += 1;
            Ok(usize::from(b) + 1)
        }
        7 => {
            if data.len() < *pos + 2 {
                return Err(FrameErr::NeedMore);
            }
            let bs = u16::from_be_bytes([data[*pos], data[*pos + 1]]);
            *pos += 2;
            Ok(usize::from(bs) + 1)
        }
        8..=15 => Ok(256usize << (bs_code - 8)),
        _ => Err(FrameErr::Invalid("The FLAC frame block size is invalid.")),
    }
}

fn parse_sample_rate(
    sr_code: u8,
    stream_sr: u32,
    data: &[u8],
    pos: &mut usize,
) -> Result<u32, FrameErr> {
    match sr_code {
        0 => Ok(stream_sr),
        1..=11 => Ok(SAMPLE_RATE_TABLE[sr_code as usize]),
        12 => {
            let Some(&b) = data.get(*pos) else {
                return Err(FrameErr::NeedMore);
            };
            *pos += 1;
            Ok(u32::from(b) * 1_000)
        }
        13 | 14 => {
            if data.len() < *pos + 2 {
                return Err(FrameErr::NeedMore);
            }
            let sr = u16::from_be_bytes([data[*pos], data[*pos + 1]]);
            *pos += 2;
            Ok(if sr_code == 13 {
                u32::from(sr)
            } else {
                u32::from(sr) * 10
            })
        }
        _ => Err(FrameErr::Invalid("The FLAC frame sample rate is invalid.")),
    }
}

fn parse_frame_header(data: &[u8], info: &StreamInfo) -> Result<FrameHeader, FrameErr> {
    if data.len() < 6 {
        return Err(FrameErr::NeedMore);
    }
    if data[0] != 0xff || (data[1] & 0xfe) != 0xf8 {
        return Err(FrameErr::Invalid("The FLAC frame sync header is invalid."));
    }
    if (data[3] & 1) != 0 {
        return Err(FrameErr::Invalid(
            "The FLAC frame header reserved bit is non-zero.",
        ));
    }
    let bs_code = data[2] >> 4;
    let sr_code = data[2] & 0x0f;
    let assignment = data[3] >> 4;
    let bps_code = (data[3] >> 1) & 0x07;
    if bs_code == 0 || sr_code == 15 || assignment > 10 || bps_code == 3 {
        return Err(FrameErr::Invalid(
            "The FLAC frame header fields are invalid.",
        ));
    }
    let frame_channels = if assignment < 8 { assignment + 1 } else { 2 };
    let frame_bps = match bps_code {
        0 => info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(FrameErr::Invalid("The FLAC frame sample depth is invalid.")),
    };
    if frame_channels != info.channels || frame_bps != info.bits_per_sample {
        return Err(FrameErr::Invalid(
            "The FLAC frame properties do not match STREAMINFO.",
        ));
    }
    let mut pos = 4usize;
    let _coded = read_coded_number(data, &mut pos)?;
    let block_size = parse_block_size(bs_code, data, &mut pos)?;
    let sample_rate = parse_sample_rate(sr_code, info.sample_rate, data, &mut pos)?;
    if sample_rate != info.sample_rate {
        return Err(FrameErr::Invalid(
            "The FLAC frame sample rate does not match STREAMINFO.",
        ));
    }
    let Some(&expected_crc8) = data.get(pos) else {
        return Err(FrameErr::NeedMore);
    };
    if crc8(&data[..pos]) != expected_crc8 {
        return Err(FrameErr::Invalid(
            "The FLAC frame header CRC-8 does not match.",
        ));
    }
    Ok(FrameHeader {
        header_len: pos + 1,
        block_size,
        assignment,
    })
}

pub(super) fn hash_interleaved_pcm(
    ch_bufs: &[Vec<i32>],
    channels: usize,
    block_size: usize,
    width: usize,
    md5_stage: &mut Vec<u8>,
    hasher: &mut Md5,
) {
    md5_stage.clear();
    match (channels, width) {
        (2, 3) => {
            md5_stage.resize(block_size * 6, 0);
            let (dsts, _) = md5_stage.as_chunks_mut::<6>();
            for ((&l, &r), dst) in ch_bufs[0][..block_size]
                .iter()
                .zip(ch_bufs[1][..block_size].iter())
                .zip(dsts)
            {
                let lb = l.to_le_bytes();
                let rb = r.to_le_bytes();
                dst[0] = lb[0];
                dst[1] = lb[1];
                dst[2] = lb[2];
                dst[3] = rb[0];
                dst[4] = rb[1];
                dst[5] = rb[2];
            }
        }
        (2, 2) => {
            md5_stage.resize(block_size * 4, 0);
            let (dsts, _) = md5_stage.as_chunks_mut::<4>();
            for ((&l, &r), dst) in ch_bufs[0][..block_size]
                .iter()
                .zip(ch_bufs[1][..block_size].iter())
                .zip(dsts)
            {
                let lb = (l as i16).to_le_bytes();
                let rb = (r as i16).to_le_bytes();
                dst[0] = lb[0];
                dst[1] = lb[1];
                dst[2] = rb[0];
                dst[3] = rb[1];
            }
        }
        (1, 3) => {
            md5_stage.resize(block_size * 3, 0);
            let (dsts, _) = md5_stage.as_chunks_mut::<3>();
            for (&s, dst) in ch_bufs[0][..block_size].iter().zip(dsts) {
                let b = s.to_le_bytes();
                dst[0] = b[0];
                dst[1] = b[1];
                dst[2] = b[2];
            }
        }
        (1, 2) => {
            md5_stage.resize(block_size * 2, 0);
            let (dsts, _) = md5_stage.as_chunks_mut::<2>();
            for (&s, dst) in ch_bufs[0][..block_size].iter().zip(dsts) {
                let b = (s as i16).to_le_bytes();
                dst[0] = b[0];
                dst[1] = b[1];
            }
        }
        _ => {
            md5_stage.reserve(block_size * channels * width);
            for i in 0..block_size {
                for ch in &ch_bufs[..channels] {
                    md5_stage.extend_from_slice(&ch[i].to_le_bytes()[..width]);
                }
            }
        }
    }
    hasher.update(md5_stage.as_slice());
}
