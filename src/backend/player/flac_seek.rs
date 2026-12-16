use decibri_decode::FlacStreamInfo;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

mod frame;

pub(super) use frame::ProbeScratch;
#[cfg(test)]
use frame::crc8;
use frame::{probe_verified_frame, probe_window_cap, verify_exact_frame};

const MAX_SEEKTABLE_BYTES: u32 = 4 * 1024 * 1024;

pub(super) struct FlacMetadata {
    pub file_len: u64,
    pub audio_start: u64,
    pub streaminfo_bytes: [u8; 34],
    pub info: FlacStreamInfo,
    pub seektable: Vec<(u64, u64)>,
}

pub(super) fn skip_id3v2(file: &mut File) -> Result<u64, String> {
    let mut hdr = [0_u8; 10];
    let valid_hdr = file.read_exact(&mut hdr).is_ok()
        && &hdr[..3] == b"ID3"
        && hdr[3] < 0xff
        && hdr[4] < 0xff
        && hdr[6..10].iter().all(|&b| b < 0x80);
    if !valid_hdr {
        return file
            .seek(SeekFrom::Start(0))
            .map_err(|e| format!("Seek failed: {e}"));
    }
    let size = (u64::from(hdr[6]) << 21)
        | (u64::from(hdr[7]) << 14)
        | (u64::from(hdr[8]) << 7)
        | u64::from(hdr[9]);
    let footer = if hdr[3] >= 4 && (hdr[5] & 0x10) != 0 {
        10_u64
    } else {
        0
    };
    file.seek(SeekFrom::Start(10 + size + footer))
        .map_err(|e| format!("Seek past ID3v2 failed: {e}"))
}

pub(super) fn read_flac_metadata(file: &mut File, file_len: u64) -> Result<FlacMetadata, String> {
    skip_id3v2(file)?;
    let mut magic = [0_u8; 4];
    file.read_exact(&mut magic)
        .map_err(|_| "Not a FLAC stream.".to_string())?;
    if &magic != b"fLaC" {
        return Err("Invalid FLAC magic.".into());
    }
    let mut streaminfo_bytes = [0_u8; 34];
    let mut info = None;
    let mut seektable = Vec::new();
    let mut raw_seektable = Vec::new();
    loop {
        let mut bh = [0_u8; 4];
        file.read_exact(&mut bh)
            .map_err(|e| format!("FLAC metadata read failed: {e}"))?;
        let (is_last, kind) = ((bh[0] & 0x80) != 0, bh[0] & 0x7f);
        let len = u32::from_be_bytes([0, bh[1], bh[2], bh[3]]);
        if kind == 0 && len == 34 {
            file.read_exact(&mut streaminfo_bytes)
                .map_err(|e| format!("STREAMINFO read failed: {e}"))?;
            info = Some(
                FlacStreamInfo::from_block(&streaminfo_bytes)
                    .map_err(|e| format!("STREAMINFO invalid: {e}"))?,
            );
        } else if kind == 3 && len > 0 && len <= MAX_SEEKTABLE_BYTES {
            read_seektable(file, len as usize, &mut raw_seektable, &mut seektable)?;
        } else {
            file.seek(SeekFrom::Current(i64::from(len)))
                .map_err(|e| format!("FLAC metadata skip failed: {e}"))?;
        }
        if is_last {
            break;
        }
    }
    let audio_start = file
        .stream_position()
        .map_err(|e| format!("Stream position failed: {e}"))?;
    let info = info.ok_or_else(|| "FLAC STREAMINFO missing.".to_string())?;
    Ok(FlacMetadata {
        file_len,
        audio_start,
        streaminfo_bytes,
        info,
        seektable,
    })
}

fn read_seektable(
    file: &mut File,
    len: usize,
    raw: &mut Vec<u8>,
    out: &mut Vec<(u64, u64)>,
) -> Result<(), String> {
    raw.resize(len, 0);
    file.read_exact(raw)
        .map_err(|e| format!("SEEKTABLE read failed: {e}"))?;
    parse_seektable_entries(raw, out);
    Ok(())
}

fn parse_seektable_entries(raw: &[u8], out: &mut Vec<(u64, u64)>) {
    for c in raw.as_chunks::<18>().0 {
        let s = u64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let off = u64::from_be_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        let samples = u16::from_be_bytes([c[16], c[17]]);
        if s != u64::MAX && samples > 0 {
            out.push((s, off));
        }
    }
    out.sort_unstable_by_key(|&(s, off)| (s, off));
    out.dedup_by_key(|entry| entry.0);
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
    scratch: &mut ProbeScratch,
) -> Result<(u64, u64), String> {
    let (mut best, mut lo, mut hi) = apply_seektable_bounds(file, meta, target)?;
    if best.1 == target {
        return Ok(best);
    }
    let seek_info = post_seek_info(&meta.streaminfo_bytes);
    let probe_cap = probe_window_cap(meta);
    while hi.saturating_sub(lo) > 16_384 {
        let mid = lo + (hi - lo) / 2;
        match probe_verified_frame(file, meta, seek_info, mid, hi, probe_cap, scratch)? {
            Some((pos, s)) if s <= target => {
                best = (pos, s);
                lo = pos.saturating_add(1);
                if s == target {
                    break;
                }
            }
            Some((pos, _)) => hi = pos,
            None => hi = mid,
        }
    }
    Ok(best)
}

fn apply_seektable_bounds(
    file: &mut File,
    meta: &FlacMetadata,
    target: u64,
) -> Result<((u64, u64), u64, u64), String> {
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
                return Ok((best, lo, hi));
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
    Ok((best, lo, hi))
}

#[cfg(test)]
#[path = "flac_seek_tests.rs"]
mod tests;
