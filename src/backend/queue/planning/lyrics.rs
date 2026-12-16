use crate::{
    media::LyricsMode,
    qobuz::{ResolvedResource, ResolvedTrack},
};
use std::{collections::HashMap, path::PathBuf};

use super::{item, next_file};
use crate::queue::{
    Extra, FileDto, FileKind, Job, JobMode, Status, TrackLyricsDto, TrackLyricsState,
    prune_orphan_extras,
};

pub(in crate::queue) fn configure_lyrics(job: &mut Job, plan: &ResolvedResource) {
    if job.dto.mode == JobMode::Booklet
        || job.only_file.is_some_and(|id| job.extras.contains_key(&id))
    {
        return;
    }
    if job.settings.output.lyrics_mode != LyricsMode::External {
        job.retain_files(|file| file.kind != FileKind::Lyrics || file.status == Status::Completed);
        prune_orphan_extras(job);
        let pending = (job.settings.output.lyrics_mode == LyricsMode::Embed)
            .then(|| TrackLyricsDto::pending(None));
        for file in &mut job.dto.files {
            if file.kind == FileKind::Audio
                && file.status == Status::Queued
                && job.only_file.is_none_or(|id| id == file.id)
            {
                file.lyrics.clone_from(&pending);
            }
        }
        return;
    }
    for (index, track) in plan.tracks.iter().enumerate() {
        ensure_external_lyric(job, index, track);
    }
}

fn ensure_external_lyric(job: &mut Job, index: usize, track: &ResolvedTrack) {
    let audio_id = job.audio_file_id(index);
    if job.only_file.is_some_and(|id| id != audio_id) {
        return;
    }
    let Some(audio_status) = job.file(audio_id).map(|file| file.status) else {
        return;
    };
    if audio_status != Status::Queued {
        return;
    }
    let lrc_id = match lyric_file(job, index) {
        Some(existing) => existing,
        None => {
            let id = next_file(job);
            let title = format!("Lyrics · {}", track.title);
            job.push_file(item(id, FileKind::Lyrics, title, track, Some(track.disc)));
            job.insert_extra(
                id,
                Extra::Lyrics {
                    track: index,
                    audio: PathBuf::new(),
                },
            );
            id
        }
    };
    if let Some(audio) = job.file_mut(audio_id) {
        audio.lyrics = Some(TrackLyricsDto::pending(Some(lrc_id)));
    }
}

pub(in crate::queue) fn lyric_file(job: &Job, index: usize) -> Option<u64> {
    if let Some(&id) = job.lyrics_by_track.get(&index)
        && matches!(job.extras.get(&id), Some(Extra::Lyrics { track, .. }) if *track == index)
    {
        return Some(id);
    }
    job.extras.iter().find_map(|(id, extra)| {
        matches!(extra, Extra::Lyrics { track, .. } if *track == index).then_some(*id)
    })
}

fn clear_pending_lyrics(file: &mut FileDto) {
    if file.kind == FileKind::Audio
        && matches!(
            file.status,
            Status::Failed | Status::Cancelled | Status::Unavailable
        )
        && file
            .lyrics
            .as_ref()
            .is_some_and(|lyrics| lyrics.state == TrackLyricsState::Pending)
    {
        file.lyrics = None;
    }
}

pub(in crate::queue) fn project_lyrics_rows(job: &Job, files: &mut Vec<FileDto>) {
    if !files.iter().any(|file| file.kind == FileKind::Lyrics) {
        for file in files.iter_mut() {
            clear_pending_lyrics(file);
        }
        return;
    }
    let projected: Vec<_> = files
        .iter()
        .filter(|file| file.kind == FileKind::Lyrics)
        .filter_map(|lrc| {
            let Extra::Lyrics { track, .. } = job.extras.get(&lrc.id)? else {
                return None;
            };
            Some((
                job.audio_file_id(*track),
                lrc.id,
                lrc.status,
                lrc.path.clone(),
                lrc.reason.clone(),
            ))
        })
        .collect();
    let audio_positions: HashMap<u64, usize> = files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.kind == FileKind::Audio)
        .map(|(idx, file)| (file.id, idx))
        .collect();
    for (audio_id, lrc_id, status, path, reason) in projected {
        let Some(&idx) = audio_positions.get(&audio_id) else {
            continue;
        };
        apply_lyric_projection(&mut files[idx], lrc_id, status, path, reason);
    }
    for file in files.iter_mut() {
        clear_pending_lyrics(file);
    }
    files.retain(|file| file.kind != FileKind::Lyrics);
}

fn apply_lyric_projection(
    audio: &mut FileDto,
    lrc_id: u64,
    status: Status,
    path: Option<PathBuf>,
    reason: Option<String>,
) {
    match status {
        Status::Queued | Status::Downloading | Status::Retrying => {
            if matches!(
                audio.status,
                Status::Failed | Status::Cancelled | Status::Unavailable
            ) {
                audio.lyrics = None;
            } else if audio
                .lyrics
                .as_ref()
                .is_none_or(|lyrics| lyrics.state == TrackLyricsState::Pending)
            {
                audio.lyrics = Some(TrackLyricsDto::pending(Some(lrc_id)));
            }
        }
        Status::Completed => {
            if audio
                .lyrics
                .as_ref()
                .is_none_or(|lyrics| lyrics.state != TrackLyricsState::Ready)
            {
                audio.lyrics = Some(TrackLyricsDto {
                    state: TrackLyricsState::Ready,
                    file_id: Some(lrc_id),
                    path: path.map(|p| p.to_string_lossy().into_owned()),
                    source: None,
                    timed: None,
                    reason: None,
                });
            }
        }
        Status::Unavailable => {
            audio.lyrics = Some(TrackLyricsDto {
                state: TrackLyricsState::Unavailable,
                file_id: Some(lrc_id),
                path: None,
                source: None,
                timed: None,
                reason,
            });
        }
        Status::Failed => {
            audio.lyrics = Some(TrackLyricsDto {
                state: TrackLyricsState::Failed,
                file_id: Some(lrc_id),
                path: None,
                source: None,
                timed: None,
                reason,
            });
        }
        Status::Cancelled => {
            if audio
                .lyrics
                .as_ref()
                .is_some_and(|lyrics| lyrics.state == TrackLyricsState::Pending)
            {
                audio.lyrics = None;
            }
        }
        Status::Incomplete => {}
    }
}
