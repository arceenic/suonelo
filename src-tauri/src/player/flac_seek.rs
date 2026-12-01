use decibri_decode::{FlacStreamDecoder, FlacStreamInfo, StreamSource};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub(super) struct FlacMetadata {
    pub file_len: u64,
    pub audio_start: u64,
    pub streaminfo_bytes: [u8; 34],
    pub info: FlacStreamInfo,
    pub seektable: Vec<(u64, u64)>,
}

pub(super) fn skip_id3v2(file: &mut File) -> Result<u64, String> {
    let mut hdr = [0_u8; 10];
    if file.read_exact(&mut hdr).is_err() || &hdr[..3] != b"ID3" {
        return file.seek(SeekFrom::Start(0)).map_err(|e| format!("Seek failed: {e}"));
    }
    let size = ((u64::from(hdr[6] & 0x7f)) << 21)
        | ((u64::from(hdr[7] & 0x7f)) << 14)
        | ((u64::from(hdr[8] & 0x7f)) << 7)
        | u64::from(hdr[9] & 0x7f);
    file.seek(SeekFrom::Start(10 + size)).map_err(|e| format!("Seek past ID3v2 failed: {e}"))
}

pub(super) fn read_flac_metadata(file: &mut File, file_len: u64) -> Result<FlacMetadata, String> {
    skip_id3v2(file)?;
    let mut magic = [0_u8; 4];
    file.read_exact(&mut magic).map_err(|_| "Not a FLAC stream.".to_string())?;
    if &magic != b"fLaC" {
        return Err("Invalid FLAC magic.".into());
    }
    let mut streaminfo_bytes = [0_u8; 34];
    let mut info = None;
    let mut seektable = Vec::new();
    loop {
        let mut bh = [0_u8; 4];
        file.read_exact(&mut bh).map_err(|e| format!("FLAC metadata read failed: {e}"))?;
        let (is_last, kind) = ((bh[0] & 0x80) != 0, bh[0] & 0x7f);
        let len = u32::from_be_bytes([0, bh[1], bh[2], bh[3]]);
        if kind == 0 && len == 34 {
            file.read_exact(&mut streaminfo_bytes).map_err(|e| format!("STREAMINFO read failed: {e}"))?;
            info = Some(FlacStreamInfo::from_block(&streaminfo_bytes).map_err(|e| format!("STREAMINFO invalid: {e}"))?);
        } else if kind == 3 && len > 0 && len <= 4 * 1024 * 1024 {
            let mut raw = vec![0_u8; len as usize];
            file.read_exact(&mut raw).map_err(|e| format!("SEEKTABLE read failed: {e}"))?;
            for c in raw.as_chunks::<18>().0 {
                let s = u64::from_be_bytes(c[0..8].try_into().unwrap());
                let off = u64::from_be_bytes(c[8..16].try_into().unwrap());
                if s != u64::MAX { seektable.push((s, off)); }
            }
        } else {
            file.seek(SeekFrom::Current(i64::from(len))).map_err(|e| format!("FLAC metadata skip failed: {e}"))?;
        }
        if is_last { break; }
    }
    let audio_start = file.stream_position().map_err(|e| format!("Stream position failed: {e}"))?;
    let info = info.ok_or_else(|| "FLAC STREAMINFO missing.".to_string())?;
    Ok(FlacMetadata { file_len, audio_start, streaminfo_bytes, info, seektable })
}

pub(super) fn post_seek_info(streaminfo_bytes: &[u8; 34]) -> FlacStreamInfo {
    let mut b = *streaminfo_bytes;
    b[13] &= 0xf0;
    b[14..34].fill(0);
    FlacStreamInfo::from_block(&b).expect("modified streaminfo remains valid")
}

pub(super) fn locate_frame_for_sample(
    file: &mut File,
    meta: &FlacMetadata,
    target: u64,
) -> Result<(u64, u64), String> {
    let mut best = (meta.audio_start, 0_u64);
    let (mut lo, mut hi) = (meta.audio_start, meta.file_len);
    let idx = meta.seektable.partition_point(|&(s, _)| s <= target);
    if idx > 0 {
        let (st_sample, st_off) = meta.seektable[idx - 1];
        let cand_pos = meta.audio_start.saturating_add(st_off);
        if cand_pos < meta.file_len
            && let Some((verified_pos, verified_sample)) = verify_exact_frame(file, meta, cand_pos)?
            && verified_sample <= target
        {
            best = (verified_pos, verified_sample);
            lo = verified_pos;
            if verified_sample == target {
                return Ok(best);
            }
        } else if st_sample == 0 && st_off == 0 {
            best = (meta.audio_start, 0);
        }
    }
    if let Some(&(next_sample, next_off)) = meta.seektable.get(idx) {
        let cand_hi = meta.audio_start.saturating_add(next_off);
        if cand_hi > lo
            && cand_hi < meta.file_len
            && verify_exact_frame(file, meta, cand_hi)?
                .is_some_and(|(_, s)| s >= next_sample && s > target)
        {
            hi = hi.min(cand_hi);
        }
    }
    while hi.saturating_sub(lo) > 16_384 {
        let mid = lo + (hi - lo) / 2;
        match probe_verified_frame(file, meta, mid, hi)? {
            Some((pos, s)) if s <= target => {
                best = (pos, s);
                lo = pos.saturating_add(1);
                if s == target { break; }
            }
            Some((pos, _)) => hi = pos,
            None => hi = mid,
        }
    }
    Ok(best)
}

fn verify_exact_frame(
    file: &mut File,
    meta: &FlacMetadata,
    pos: u64,
) -> Result<Option<(u64, u64)>, String> {
    let win_len = meta.file_len.saturating_sub(pos).min(16) as usize;
    if win_len < 7 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(pos)).map_err(|e| format!("FLAC seek error: {e}"))?;
    let mut hdr = [0_u8; 16];
    let mut read = 0_usize;
    while read < win_len {
        let n = file.read(&mut hdr[read..win_len]).map_err(|e| format!("FLAC read error: {e}"))?;
        if n == 0 { break; }
        read += n;
    }
    Ok(parse_frame_start(meta, &hdr[..read]).map(|s| (pos, s)))
}

fn probe_verified_frame(
    file: &mut File,
    meta: &FlacMetadata,
    from: u64,
    limit: u64,
) -> Result<Option<(u64, u64)>, String> {
    let win_len = limit.saturating_sub(from).min(131_072) as usize;
    if win_len < 7 { return Ok(None); }
    file.seek(SeekFrom::Start(from)).map_err(|e| format!("FLAC seek error: {e}"))?;
    let mut buf = vec![0_u8; win_len];
    let mut read = 0_usize;
    while read < win_len {
        let n = file.read(&mut buf[read..]).map_err(|e| format!("FLAC read error: {e}"))?;
        if n == 0 { break; }
        read += n;
    }
    let seek_info = post_seek_info(&meta.streaminfo_bytes);
    let mut tmp = Vec::new();
    for pos in 0..read.saturating_sub(6) {
        if buf[pos] == 0xff && (buf[pos + 1] & 0xfe) == 0xf8
            && let Some(start_sample) = parse_frame_start(meta, &buf[pos..read])
        {
            let mut dec = FlacStreamDecoder::frames_with_stream_info(seek_info);
            if dec.push(&buf[pos..read]).is_ok()
                && (dec.pull(&mut tmp, 1).unwrap_or(0) > 0 || dec.finish(&mut tmp).unwrap_or(0) > 0)
            {
                return Ok(Some((from + pos as u64, start_sample)));
            }
            tmp.clear();
        }
    }
    Ok(None)
}

fn parse_frame_start(meta: &FlacMetadata, slice: &[u8]) -> Option<u64> {
    if slice.len() < 7 || slice[0] != 0xff || (slice[1] & 0xfe) != 0xf8 || (slice[3] & 0x01) != 0 {
        return None;
    }
    let (bs_code, sr_code, ch_code, bps_code) = (slice[2] >> 4, slice[2] & 0x0f, slice[3] >> 4, (slice[3] >> 1) & 0x07);
    if bs_code == 0 || sr_code == 15 || ch_code > 10 || matches!(bps_code, 3 | 7) { return None; }
    let ch = if ch_code <= 7 { u16::from(ch_code) + 1 } else { 2 };
    if ch != meta.info.spec.channels { return None; }
    let frame_bps = match bps_code {
        0 => meta.info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        _ => return None,
    };
    if frame_bps != meta.info.bits_per_sample { return None; }
    let (num, nbytes) = read_utf8_varint(&slice[4..])?;
    let bs_extra = match bs_code { 6 => 1, 7 => 2, _ => 0 };
    let sr_off = 4 + nbytes + bs_extra;
    let sr_extra = match sr_code { 12 => 1, 13 | 14 => 2, _ => 0 };
    let idx = sr_off + sr_extra;
    if idx >= slice.len() || crc8(&slice[..idx]) != slice[idx] { return None; }
    let frame_sr = match sr_code {
        0 => meta.info.spec.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => u32::from(slice[sr_off]) * 1_000,
        13 => u32::from(u16::from_be_bytes([slice[sr_off], slice[sr_off + 1]])),
        14 => u32::from(u16::from_be_bytes([slice[sr_off], slice[sr_off + 1]])) * 10,
        _ => return None,
    };
    if frame_sr != meta.info.spec.sample_rate { return None; }
    let max_bs = u16::from_be_bytes([meta.streaminfo_bytes[2], meta.streaminfo_bytes[3]]);
    if (slice[1] & 1) == 1 {
        Some(num)
    } else if max_bs > 0 {
        Some(num.saturating_mul(u64::from(max_bs)))
    } else {
        None
    }
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0_u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 { crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 }; }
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
    if buf.len() < len { return None; }
    let mut val = u64::from(first & ((1_u8 << (7 - len)) - 1));
    for &b in &buf[1..len] {
        if (b & 0xc0) != 0x80 { return None; }
        val = (val << 6) | u64::from(b & 0x3f);
    }
    Some((val, len))
}
