use crate::{media, qobuz::ResolvedTrack};
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

use super::{ReleaseScope, sort_job_files};
use crate::queue::{
    Extra, FileKind, Job, JobMode, TrackLyricsDto,
    planning::{item, next_file},
};

pub(super) fn append_tracks_to_job(job: &mut Job, new_tracks: Vec<ResolvedTrack>) -> bool {
    let Some(plan_arc) = job.plan.as_mut() else {
        return false;
    };
    let mut appended = Vec::with_capacity(new_tracks.len());
    {
        let plan = Arc::make_mut(plan_arc);
        for track in new_tracks {
            let index = plan.tracks.len();
            plan.tracks.push(track);
            appended.push(index);
        }
    }
    let Some(plan) = job.plan.clone() else {
        return false;
    };
    let added = match job.dto.mode {
        JobMode::Audio => append_audio_tracks(job, &plan.tracks, &appended),
        JobMode::Booklet => append_booklet_tracks(job, &plan.tracks, &appended),
    };
    job.sync_plan_index();
    added
}

fn append_audio_tracks(job: &mut Job, tracks: &[ResolvedTrack], appended: &[usize]) -> bool {
    let mut added = false;
    for &index in appended {
        let Some(track) = tracks.get(index) else {
            continue;
        };
        let file_id = next_file(job);
        let mut file = item(
            file_id,
            FileKind::Audio,
            track.title.clone(),
            track,
            Some(track.disc),
        );
        file.generation = job.generation;
        file.lyrics = (job.settings.output.lyrics_mode != media::LyricsMode::Off)
            .then(|| TrackLyricsDto::pending(None));
        job.audio_file_ids.insert(index, file_id);
        job.push_file(file);
        if let Some(ReleaseScope::Tracks(ids)) = &mut job.release_scope {
            ids.insert(track.id.clone());
        }
        added = true;
    }
    job.sync_audio_index();
    sort_job_files(job);
    added
}

fn append_booklet_tracks(job: &mut Job, tracks: &[ResolvedTrack], appended: &[usize]) -> bool {
    let existing_booklets: BTreeSet<(String, String)> = job
        .extras
        .values()
        .filter_map(|extra| match extra {
            Extra::Booklet { track, source, .. } => tracks
                .get(*track)
                .map(|t| (t.album_id.clone(), source.id.clone())),
            _ => None,
        })
        .collect();
    let mut added = false;
    for &index in appended {
        let Some(track) = tracks.get(index) else {
            continue;
        };
        if track.unavailable.is_some() {
            continue;
        }
        for source in media::resolve_booklets(&track.album, job.settings.output.safe_mode) {
            if existing_booklets.contains(&(track.album_id.clone(), source.id.clone())) {
                continue;
            }
            let file_id = next_file(job);
            let mut file = item(file_id, FileKind::Booklet, source.name.clone(), track, None);
            file.generation = job.generation;
            job.push_file(file);
            job.insert_extra(
                file_id,
                Extra::Booklet {
                    track: index,
                    directory: PathBuf::new(),
                    source,
                },
            );
            added = true;
        }
    }
    added
}
