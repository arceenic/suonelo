use super::FlacMetadata;
use decibri_decode::{FlacStreamDecoder, FlacStreamInfo, StreamSource};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

const MIN_PROBE_BYTES: usize = 16_384;
pub(super) const MAX_PROBE_BYTES: usize = 131_072;

const FLAC_CRC8_LUT: [u8; 256] = {
    let mut lut = [0_u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            bit += 1;
        }
        lut[i] = crc;
        i += 1;
    }
    lut
};

#[derive(Default)]
pub(in super::super) struct ProbeScratch {
    buf: Vec<u8>,
    pcm: Vec<f32>,
}

pub(super) fn probe_window_cap(meta: &FlacMetadata) -> usize {
    let max_frame = u32::from_be_bytes([
        0,
        meta.streaminfo_bytes[7],
        meta.streaminfo_bytes[8],
        meta.streaminfo_bytes[9],
    ]);
    if max_frame > 0 {
        (max_frame as usize)
            .saturating_mul(2)
            .clamp(MIN_PROBE_BYTES, MAX_PROBE_BYTES)
    } else {
        let max_bs = u16::from_be_bytes([meta.streaminfo_bytes[2], meta.streaminfo_bytes[3]]);
        usize::from(max_bs.max(4096))
            .saturating_mul(usize::from(meta.info.spec.channels.max(1)))
            .saturating_mul(4)
            .clamp(32_768, MAX_PROBE_BYTES)
    }
}

pub(super) fn verify_exact_frame(
    file: &mut File,
    meta: &FlacMetadata,
    pos: u64,
) -> Result<Option<(u64, u64)>, String> {
    let win_len = meta.file_len.saturating_sub(pos).min(16) as usize;
    if win_len < 7 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(pos))
        .map_err(|e| format!("FLAC seek error: {e}"))?;
    let mut hdr = [0_u8; 16];
    let mut read = 0_usize;
    while read < win_len {
        let n = file
            .read(&mut hdr[read..win_len])
            .map_err(|e| format!("FLAC read error: {e}"))?;
        if n == 0 {
            break;
        }
        read += n;
    }
    Ok(parse_frame_start(meta, &hdr[..read]).map(|s| (pos, s)))
}

pub(super) fn probe_verified_frame(
    file: &mut File,
    meta: &FlacMetadata,
    seek_info: FlacStreamInfo,
    from: u64,
    limit: u64,
    probe_cap: usize,
    scratch: &mut ProbeScratch,
) -> Result<Option<(u64, u64)>, String> {
    let win_len = limit.saturating_sub(from).min(probe_cap as u64) as usize;
    if win_len < 7 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(from))
        .map_err(|e| format!("FLAC seek error: {e}"))?;
    scratch.buf.resize(win_len, 0);
    let mut read = 0_usize;
    while read < win_len {
        let n = file
            .read(&mut scratch.buf[read..win_len])
            .map_err(|e| format!("FLAC read error: {e}"))?;
        if n == 0 {
            break;
        }
        read += n;
    }
    let slice = &scratch.buf[..read];
    for pos in 0..read.saturating_sub(6) {
        if slice[pos] == 0xff
            && (slice[pos + 1] & 0xfe) == 0xf8
            && let Some(start_sample) = parse_frame_start(meta, &slice[pos..read])
        {
            scratch.pcm.clear();
            let mut dec = FlacStreamDecoder::frames_with_stream_info(seek_info);
            if dec.push(&slice[pos..read]).is_ok()
                && (dec.pull(&mut scratch.pcm, 1).unwrap_or(0) > 0
                    || dec.finish(&mut scratch.pcm).unwrap_or(0) > 0)
            {
                return Ok(Some((from + pos as u64, start_sample)));
            }
        }
    }
    Ok(None)
}

fn parse_frame_start(meta: &FlacMetadata, slice: &[u8]) -> Option<u64> {
    if slice.len() < 7 || slice[0] != 0xff || (slice[1] & 0xfe) != 0xf8 || (slice[3] & 0x01) != 0 {
        return None;
    }
    let (bs_code, sr_code, ch_code, bps_code) = (
        slice[2] >> 4,
        slice[2] & 0x0f,
        slice[3] >> 4,
        (slice[3] >> 1) & 0x07,
    );
    if bs_code == 0 || sr_code == 15 || ch_code > 10 || matches!(bps_code, 3 | 7) {
        return None;
    }
    let ch = if ch_code <= 7 {
        u16::from(ch_code) + 1
    } else {
        2
    };
    if ch != meta.info.spec.channels
        || frame_bps(bps_code, meta.info.bits_per_sample)? != meta.info.bits_per_sample
    {
        return None;
    }
    let (num, nbytes) = read_utf8_varint(&slice[4..])?;
    let sr_off = 4
        + nbytes
        + match bs_code {
            6 => 1,
            7 => 2,
            _ => 0,
        };
    let sr_extra = match sr_code {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let idx = sr_off + sr_extra;
    if idx >= slice.len() || crc8(&slice[..idx]) != slice[idx] {
        return None;
    }
    if frame_sample_rate(sr_code, slice, sr_off, meta.info.spec.sample_rate)?
        != meta.info.spec.sample_rate
    {
        return None;
    }
    let max_bs = u16::from_be_bytes([meta.streaminfo_bytes[2], meta.streaminfo_bytes[3]]);
    if (slice[1] & 1) == 1 {
        Some(num)
    } else if max_bs > 0 {
        Some(num.saturating_mul(u64::from(max_bs)))
    } else {
        None
    }
}

fn frame_bps(code: u8, stream_bps: u8) -> Option<u8> {
    match code {
        0 => Some(stream_bps),
        1 => Some(8),
        2 => Some(12),
        4 => Some(16),
        5 => Some(20),
        6 => Some(24),
        _ => None,
    }
}

fn frame_sample_rate(code: u8, slice: &[u8], off: usize, stream_rate: u32) -> Option<u32> {
    match code {
        0 => Some(stream_rate),
        1 => Some(88_200),
        2 => Some(176_400),
        3 => Some(192_000),
        4 => Some(8_000),
        5 => Some(16_000),
        6 => Some(22_050),
        7 => Some(24_000),
        8 => Some(32_000),
        9 => Some(44_100),
        10 => Some(48_000),
        11 => Some(96_000),
        12 => Some(u32::from(slice[off]) * 1_000),
        13 => Some(u32::from(u16::from_be_bytes([slice[off], slice[off + 1]]))),
        14 => Some(u32::from(u16::from_be_bytes([slice[off], slice[off + 1]])) * 10),
        _ => None,
    }
}

pub(super) fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in bytes {
        crc = FLAC_CRC8_LUT[usize::from(crc ^ b)];
    }
    crc
}

fn read_utf8_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let len = match first {
        0x00..=0x7f => return Some((u64::from(first), 1)),
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        0xf8..=0xfb => 5,
        0xfc..=0xfd => 6,
        0xfe => 7,
        _ => return None,
    };
    if buf.len() < len {
        return None;
    }
    let mut val = u64::from(first & ((1_u8 << (7 - len)) - 1));
    for &b in &buf[1..len] {
        if (b & 0xc0) != 0x80 {
            return None;
        }
        val = (val << 6) | u64::from(b & 0x3f);
    }
    Some((val, len))
}
