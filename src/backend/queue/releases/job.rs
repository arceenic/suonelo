use crate::{
    qobuz::{CanonicalResource, ResourceKind},
    search::activity::event_time,
    storage::Settings,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tokio_util::sync::CancellationToken;

use super::ReleaseScope;
use crate::queue::{FileKind, Job, JobDto, JobMode, Phase, Status};

pub(in crate::queue) fn release_subtitle(
    artist: Option<&str>,
    mode: JobMode,
    selected: usize,
    total: Option<usize>,
) -> String {
    let prefix = match artist.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("{name} · Album"),
        None => "Album".to_owned(),
    };
    match mode {
        JobMode::Booklet => {
            let unit = if selected == 1 { "PDF" } else { "PDFs" };
            format!("{prefix} · {selected} {unit}")
        }
        JobMode::Audio => {
            if let Some(total) = total.filter(|total| *total > selected) {
                format!("{prefix} · {selected} of {total} tracks")
            } else {
                let unit = if selected == 1 { "track" } else { "tracks" };
                format!("{prefix} · {selected} {unit}")
            }
        }
    }
}

pub(in crate::queue) fn update_release_subtitle(job: &mut Job) {
    let primary = job.dto.mode.primary_file();
    let planned_count = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == primary)
        .count();
    let count = if planned_count > 0 || job.plan.is_some() {
        planned_count
    } else {
        match &job.release_scope {
            Some(ReleaseScope::Tracks(ids)) => ids.len(),
            Some(ReleaseScope::Full) => job.release_total_tracks.unwrap_or(0),
            None => 0,
        }
    };
    if job.dto.mode == JobMode::Audio
        && job.plan.is_some()
        && job
            .release_total_tracks
            .is_some_and(|total| total > 0 && planned_count >= total)
        && job.release_scope.is_some()
    {
        job.release_scope = Some(ReleaseScope::Full);
    }
    if count == 0 && job.plan.is_none() {
        job.dto.subtitle = job.release_artist.clone().unwrap_or_default();
        return;
    }
    job.dto.subtitle = release_subtitle(
        job.release_artist.as_deref(),
        job.dto.mode,
        count,
        job.release_total_tracks,
    );
}

pub(in crate::queue) fn sort_job_files(job: &mut Job) {
    let Some(plan) = &job.plan else {
        return;
    };
    let mut audio = Vec::new();
    let mut extras = Vec::new();
    for file in job.dto.files.drain(..) {
        if file.kind == FileKind::Audio {
            audio.push(file);
        } else {
            extras.push(file);
        }
    }
    audio.sort_by(|a, b| {
        let sort_key = |file_id: u64| {
            job.audio_track_index(file_id)
                .and_then(|idx| plan.tracks.get(idx))
                .map(|t| {
                    (
                        t.disc,
                        if t.number > 0 { t.number } else { u32::MAX },
                        t.id.as_str(),
                        file_id,
                    )
                })
        };
        sort_key(a.id).cmp(&sort_key(b.id))
    });
    job.dto.files = audio;
    job.dto.files.extend(extras);
    job.sync_file_index();
}

pub(super) struct SingleJobSpec<'a> {
    pub(super) id: u64,
    pub(super) link: CanonicalResource,
    pub(super) settings: &'a Settings,
    pub(super) batch: u64,
    pub(super) reason: &'a str,
    pub(super) quality_override: Option<u8>,
    pub(super) search_origin: bool,
    pub(super) album_row: bool,
    pub(super) release_id: Option<String>,
    pub(super) release_scope: Option<ReleaseScope>,
    pub(super) album_title: Option<String>,
    pub(super) album_artist: Option<String>,
    pub(super) total_tracks: Option<usize>,
}

pub(super) fn build_single_job(spec: SingleJobSpec<'_>) -> Job {
    let resource_kind = if spec.release_id.is_some() {
        ResourceKind::Album
    } else {
        spec.link.key.kind
    };
    let title = spec
        .album_title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| spec.link.original_url.clone());
    let mut job = Job {
        dto: JobDto {
            id: spec.id,
            url: spec.link.original_url.clone(),
            title,
            subtitle: String::new(),
            edition: None,
            mode: JobMode::from_settings(spec.settings),
            generation: 0,
            progress: Some(0),
            clearable: true,
            thumbnail: None,
            resource_kind,
            status: Status::Queued,
            reason: Some(spec.reason.into()),
            drive_blocked: false,
            can_retry: false,
            files: Vec::new(),
        },
        link: spec.link,
        settings: spec.settings.clone(),
        phase: Phase::Waiting,
        batch: spec.batch,
        generation: 0,
        cancel: CancellationToken::new(),
        running: false,
        suspended: false,
        restored_files: BTreeMap::new(),
        restored_order: Vec::new(),
        plan: None,
        pinned: BTreeMap::new(),
        paths: BTreeMap::new(),
        extras: BTreeMap::new(),
        asset_roots: BTreeMap::new(),
        only_file: None,
        retrying: false,
        drive_retry: BTreeSet::new(),
        active_drive_blocks: BTreeSet::new(),
        blocked_destination: None,
        playlist_path: None,
        playlist_reserved: false,
        playlist_only_status: None,
        artwork_failures: BTreeMap::new(),
        missing_embedded: BTreeSet::new(),
        quality_override: spec.quality_override,
        activity_at: Some(event_time()),
        search_coverage: None,
        search_origin: spec.search_origin,
        replacements: HashMap::new(),
        approved_replacement: None,
        row_order: (spec.id, 0),
        album_row: spec.album_row,
        playlist: None,
        release_id: spec.release_id,
        release_scope: spec.release_scope,
        release_total_tracks: spec.total_tracks,
        release_artist: spec.album_artist,
        audio_file_ids: BTreeMap::new(),
        pending_additions: None,
        resolving_additions: false,
        file_index: HashMap::new(),
        audio_track_by_file_id: HashMap::new(),
        plan_track_ids: HashSet::new(),
        lyrics_by_track: HashMap::new(),
    };
    if job.release_id.is_some() {
        update_release_subtitle(&mut job);
    }
    job
}
