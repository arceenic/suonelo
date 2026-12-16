use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

use super::super::{
    AudioFormat, MediaError, OutputOptions, blocking, copy_stage, metadata,
    output_store::{CheckCancelled, Stage},
};
use crate::qobuz::{Lyrics, ResolvedTrack};

fn strip_padding_blocks(header: &[u8]) -> Option<Vec<u8>> {
    if header.len() < 42 || &header[..4] != b"fLaC" {
        return None;
    }
    let mut out = Vec::with_capacity(header.len());
    out.extend_from_slice(b"fLaC");
    let mut pos = 4usize;
    let mut last_hdr_pos: Option<usize> = None;
    while pos + 4 <= header.len() {
        let hdr = header[pos];
        let is_last = (hdr & 0x80) != 0;
        let kind = hdr & 0x7f;
        let len = ((header[pos + 1] as usize) << 16)
            | ((header[pos + 2] as usize) << 8)
            | (header[pos + 3] as usize);
        let end = pos.checked_add(4)?.checked_add(len)?;
        if end > header.len() {
            return None;
        }
        if kind != 1 {
            if let Some(prev) = last_hdr_pos {
                out[prev] &= 0x7f;
            }
            last_hdr_pos = Some(out.len());
            out.extend_from_slice(&header[pos..end]);
        }
        pos = end;
        if is_last {
            break;
        }
    }
    if pos != header.len() {
        return None;
    }
    let prev = last_hdr_pos?;
    out[prev] |= 0x80;
    Some(out)
}

fn fit_header_to_offset(tagged: &mut Vec<u8>, target: usize) -> bool {
    if tagged.len() == target {
        return true;
    }
    if tagged.len() > target || tagged.len() < 42 || &tagged[..4] != b"fLaC" {
        return false;
    }
    let mut pos = 4usize;
    let mut last_info = None;
    while pos + 4 <= tagged.len() {
        let hdr = tagged[pos];
        let is_last = (hdr & 0x80) != 0;
        let kind = hdr & 0x7f;
        let len = ((tagged[pos + 1] as usize) << 16)
            | ((tagged[pos + 2] as usize) << 8)
            | (tagged[pos + 3] as usize);
        let end = pos + 4 + len;
        if end > tagged.len() {
            return false;
        }
        pos = end;
        if is_last {
            if pos == tagged.len() {
                last_info = Some((end - 4 - len, kind, len));
            }
            break;
        }
    }
    let Some((last_hdr_pos, last_kind, last_len)) = last_info else {
        return false;
    };
    let gap = target - tagged.len();
    if last_kind == 1 && last_len + gap <= 0xFF_FFFF {
        let len_bytes = ((last_len + gap) as u32).to_be_bytes();
        tagged[last_hdr_pos + 1..last_hdr_pos + 4].copy_from_slice(&len_bytes[1..]);
        tagged.resize(target, 0);
        return true;
    }
    if gap >= 4 && gap - 4 <= 0xFF_FFFF {
        tagged[last_hdr_pos] &= 0x7f;
        let pad_bytes = ((gap - 4) as u32).to_be_bytes();
        tagged.extend_from_slice(&[0x81, pad_bytes[1], pad_bytes[2], pad_bytes[3]]);
        tagged.resize(target, 0);
        return true;
    }
    false
}

fn write_tags_flac_inplace_or_direct(
    stage_path: &Path,
    audio_offset: u64,
    track: &ResolvedTrack,
    options: &OutputOptions,
    lyrics: Option<&Lyrics>,
    cover: Option<&Path>,
) -> Result<(), MediaError> {
    if let Ok(target) = usize::try_from(audio_offset)
        && target > 42
        && let Some(parent) = stage_path.parent()
    {
        let mut header = vec![0u8; target];
        {
            let mut file = File::open(stage_path).map_err(MediaError::disk)?;
            file.read_exact(&mut header).map_err(MediaError::disk)?;
        }
        if let Some(stub_bytes) = strip_padding_blocks(&header) {
            let stub = tempfile::Builder::new()
                .prefix(".suonelo-tagstub-")
                .suffix(".flac")
                .tempfile_in(parent)
                .map_err(MediaError::disk)?
                .into_temp_path();
            fs::write(&stub, &stub_bytes).map_err(MediaError::disk)?;
            metadata::write_tags(&stub, AudioFormat::Flac, track, options, lyrics, cover)?;
            let mut tagged = fs::read(&stub).map_err(MediaError::disk)?;
            drop(stub);
            if fit_header_to_offset(&mut tagged, target) {
                let mut out = OpenOptions::new()
                    .write(true)
                    .open(stage_path)
                    .map_err(MediaError::disk)?;
                out.seek(SeekFrom::Start(0)).map_err(MediaError::disk)?;
                out.write_all(&tagged).map_err(MediaError::disk)?;
                return out.flush().map_err(MediaError::disk);
            }
        }
    }
    metadata::write_tags(stage_path, AudioFormat::Flac, track, options, lyrics, cover)
}

pub(super) struct TagPayload {
    pub(super) track: ResolvedTrack,
    pub(super) options: OutputOptions,
    pub(super) lyrics: Option<Lyrics>,
    pub(super) cover: Option<PathBuf>,
}

pub(super) async fn tag_flac_stage(
    payload: TagPayload,
    stage_path: PathBuf,
    audio_offset: u64,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    cancel.check()?;
    blocking(move || {
        write_tags_flac_inplace_or_direct(
            &stage_path,
            audio_offset,
            &payload.track,
            &payload.options,
            payload.lyrics.as_ref(),
            payload.cover.as_deref(),
        )
    })
    .await
}

pub(super) async fn tag_copy(
    payload: TagPayload,
    base: &Path,
    edited: &Stage,
    format: AudioFormat,
    cancel: &CancellationToken,
) -> Result<(), MediaError> {
    copy_stage(base, edited.path(), cancel).await?;
    let path = edited.path().to_owned();
    blocking(move || {
        metadata::write_tags(
            &path,
            format,
            &payload.track,
            &payload.options,
            payload.lyrics.as_ref(),
            payload.cover.as_deref(),
        )
    })
    .await
}
