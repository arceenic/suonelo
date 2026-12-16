mod assets;
mod lyrics;

pub(super) use assets::{plan_assets, plan_assets_for, refresh_cover_warnings};
pub(super) use lyrics::{configure_lyrics, lyric_file, project_lyrics_rows};

use crate::{
    media,
    qobuz::{ResolvedResource, ResolvedTrack},
};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
};

use super::{
    Extra, FileDto, FileKind, FilePhase, Job, JobMode, Phase, Status, TrackLyricsDto,
    releases::update_release_subtitle,
};

pub(super) fn plan_file_rows(job: &mut Job, plan: &ResolvedResource) {
    job.audio_file_ids.clear();
    if !job.restored_files.is_empty() {
        job.paths.clear();
    }
    let initial_lyrics = (job.settings.output.lyrics_mode != media::LyricsMode::Off)
        .then(|| TrackLyricsDto::pending(None));
    match job.dto.mode {
        JobMode::Audio => {
            job.dto.files = plan
                .tracks
                .iter()
                .enumerate()
                .map(|(index, track)| {
                    let id = index as u64 + 1;
                    job.audio_file_ids.insert(index, id);
                    let mut file = item(
                        id,
                        FileKind::Audio,
                        track.title.clone(),
                        track,
                        Some(track.disc),
                    );
                    file.lyrics.clone_from(&initial_lyrics);
                    if let Some(mut saved) = job.restored_files.remove(&track.id) {
                        if saved.status == Status::Completed {
                            saved.id = id;
                            saved.generation = job.generation;
                            if let Some(path) = &saved.path {
                                job.paths.insert(index, path.clone());
                            }
                            file = saved;
                        } else {
                            file.attempt = saved.attempt;
                        }
                    }
                    file
                })
                .collect();
        }
        JobMode::Booklet => {
            job.dto.files.clear();
            plan_booklet_rows(job, plan);
        }
    }
    job.sync_audio_index();
    job.sync_file_index();
}

pub(super) fn job_subtitle(label: &str, mode: JobMode, count: usize) -> String {
    let unit = match mode {
        JobMode::Audio if count == 1 => "track",
        JobMode::Audio => "tracks",
        JobMode::Booklet => "PDFs",
    };
    format!("{label} · {count} {unit}")
}

pub(super) fn hold_planned_job(job: &mut Job) {
    job.phase = Phase::Held;
    job.dto.status = Status::Queued;
    job.dto.reason = Some("Waiting for the submission plan.".into());
    if job.dto.mode == JobMode::Booklet && job.dto.files.is_empty() {
        job.phase = Phase::Finished;
        job.dto.status = Status::Failed;
        job.dto.reason = Some("Qobuz returned no downloadable booklets for this resource.".into());
    }
}

pub(super) fn item(
    id: u64,
    kind: FileKind,
    title: String,
    track: &ResolvedTrack,
    disc: Option<u32>,
) -> FileDto {
    FileDto {
        id,
        kind,
        title,
        disc,
        status: Status::Queued,
        progress: Some(0),
        generation: 0,
        attempt: 0,
        phase: FilePhase::Queued,
        received_bytes: 0,
        total_bytes: None,
        final_size_bytes: None,
        quality: None,
        path: None,
        conflict_path: None,
        replacement_token: None,
        reason: None,
        reused: false,
        independent_retry: matches!(
            kind,
            FileKind::Audio | FileKind::Artwork | FileKind::Booklet | FileKind::Playlist
        ),
        lyrics: None,
        album: crate::qobuz::format_album_title(&track.album),
        edition: crate::qobuz::album_version(&track.album),
    }
}

pub(super) fn next_file(job: &Job) -> u64 {
    job.dto
        .files
        .iter()
        .map(|file| file.id)
        .max()
        .unwrap_or_default()
        + 1
}

pub(super) fn plan_booklet_rows(job: &mut Job, plan: &ResolvedResource) {
    let mut albums = BTreeSet::new();
    for (index, track) in plan.tracks.iter().enumerate() {
        if track.unavailable.is_some() || !albums.insert(&track.album_id) {
            continue;
        }
        for source in media::resolve_booklets(&track.album, job.settings.output.safe_mode) {
            let id = next_file(job);
            job.push_file(item(
                id,
                FileKind::Booklet,
                source.name.clone(),
                track,
                None,
            ));
            job.insert_extra(
                id,
                Extra::Booklet {
                    track: index,
                    directory: PathBuf::new(),
                    source,
                },
            );
        }
    }
}

pub(super) fn apply_album_plan(
    job: &mut Job,
    label: &str,
    mut plan: Arc<ResolvedResource>,
    subtitle: Option<String>,
    thumbnail: Option<Arc<str>>,
) {
    if !job.restored_order.is_empty() {
        let order: HashMap<_, _> = std::mem::take(&mut job.restored_order)
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        Arc::make_mut(&mut plan)
            .tracks
            .sort_by_key(|track| order.get(&track.id).copied().unwrap_or(usize::MAX));
    }
    job.dto.title.clone_from(&plan.title);
    job.dto.edition.clone_from(&plan.edition);
    job.dto.thumbnail = thumbnail;
    if let Some(first) = plan.tracks.first() {
        if job.release_artist.is_none() {
            job.release_artist = first.album_artist();
        }
        if job.release_total_tracks.is_none() {
            job.release_total_tracks = first.album_total_tracks();
        }
    }
    plan_file_rows(job, &plan);
    job.plan = Some(plan);
    job.sync_plan_index();
    if let Some(subtitle) = subtitle {
        job.dto.subtitle = subtitle;
    } else if job.release_id.is_some() || label == "Album" {
        update_release_subtitle(job);
    } else {
        job.dto.subtitle = job_subtitle(label, job.dto.mode, job.dto.files.len());
    }
}

pub(super) fn fallback_sequence(plan: &ResolvedResource, index: usize) -> usize {
    let track = &plan.tracks[index];
    if track.number > 0 {
        return track.number as usize;
    }
    let original = if track.id.is_empty() {
        index
    } else {
        plan.tracks[..=index]
            .iter()
            .position(|candidate| candidate.id == track.id)
            .unwrap_or(index)
    };
    plan.tracks[..=original]
        .iter()
        .filter(|candidate| candidate.album_id == track.album_id && candidate.disc == track.disc)
        .count()
}

pub(super) fn release_groups(plan: &ResolvedResource) -> Vec<(&str, Vec<usize>)> {
    let mut by_album = HashMap::new();
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (index, track) in plan.tracks.iter().enumerate() {
        let album = track.album_id.as_str();
        let next = groups.len();
        let group = *by_album.entry(album).or_insert(next);
        if group == next {
            groups.push((album, Vec::new()));
        }
        groups[group].1.push(index);
    }
    groups
}
