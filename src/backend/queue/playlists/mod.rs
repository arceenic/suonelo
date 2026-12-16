mod export;

pub(super) use export::write_playlist;
#[cfg(test)]
pub(super) use export::{playlist_file, playlist_input};

use crate::qobuz::{ResolvedResource, ResourceKind};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;

use super::{
    Extra, FileKind, Job, JobMode, Phase, Queue, Status,
    planning::{apply_album_plan, hold_planned_job, next_file, release_groups},
    releases::ReleaseScope,
};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PlaylistMember {
    pub(super) group: u64,
    pub(super) positions: Vec<usize>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PlaylistGroup {
    pub(super) source_id: String,
    pub(super) title: String,
    pub(super) members: Vec<u64>,
    pub(super) saved: BTreeMap<usize, PathBuf>,
    pub(super) output: Option<PathBuf>,
    pub(super) pending: bool,
}

impl Queue {
    pub(super) fn install_album_rows(&mut self, id: u64, plan: &ResolvedResource) {
        let Some(template) = self.jobs.get(&id).cloned() else {
            return;
        };
        let parent_kind = template.link.key.kind;
        let playlist = parent_kind == ResourceKind::Playlist;
        let mut members = Vec::new();

        for (index, (album, positions)) in release_groups(plan).into_iter().enumerate() {
            let row_id = if index == 0 {
                id
            } else {
                self.next_id += 1;
                self.next_id
            };
            let job = build_album_row(
                &template, id, row_id, index, album, positions, plan, playlist,
            );
            self.jobs.insert(row_id, job);
            self.sync_job_indexes(row_id);
            members.push(row_id);
        }

        if let Some(batch) = self.batches.get_mut(&template.batch)
            && let Some(index) = batch.jobs.iter().position(|job| *job == id)
        {
            batch.jobs.splice(index..=index, members.iter().copied());
        }
        if playlist {
            self.playlists.insert(
                id,
                PlaylistGroup {
                    source_id: template.link.key.id,
                    title: plan.title.clone(),
                    members,
                    saved: BTreeMap::new(),
                    output: None,
                    pending: false,
                },
            );
        }
    }

    pub(super) fn remember_playlist_paths(&mut self, id: u64) {
        let Some(job) = self.jobs.get(&id) else {
            return;
        };
        let Some(member) = &job.playlist else { return };
        let Some(group) = self.playlists.get_mut(&member.group) else {
            return;
        };
        for (local, path) in &job.paths {
            if let Some(position) = member.positions.get(*local)
                && group.saved.get(position) != Some(path)
            {
                group.saved.insert(*position, path.clone());
                group.pending = true;
            }
        }
    }

    pub(super) fn playlist_owner(&self, group: &PlaylistGroup) -> Option<u64> {
        group.members.iter().copied().find(|id| {
            self.jobs
                .get(id)
                .is_some_and(|job| job.dto.mode == JobMode::Audio)
        })
    }

    pub(super) fn playlist_ready(&self, group: &PlaylistGroup, running: Option<u64>) -> bool {
        group.members.iter().all(|id| {
            running == Some(*id)
                || self
                    .jobs
                    .get(id)
                    .is_none_or(|job| job.phase == Phase::Finished && !job.running)
        })
    }

    pub(super) fn remove_job_row(&mut self, id: u64) {
        self.remember_playlist_paths(id);
        let Some(job) = self.remove_job_entry(id) else {
            return;
        };
        let Some(member) = job.playlist else { return };
        let Some(group) = self.playlists.get_mut(&member.group) else {
            return;
        };
        group.members.retain(|member| *member != id);
        if group.members.is_empty() {
            self.playlists.remove(&member.group);
            return;
        }
        if let Some(mut file) = job
            .dto
            .files
            .into_iter()
            .find(|file| file.kind == FileKind::Playlist)
        {
            let members = group.members.clone();
            let group_output = group.output.clone();
            group.pending |= matches!(
                file.status,
                Status::Queued | Status::Cancelled | Status::Downloading | Status::Retrying
            );
            if let Some(owner) = members
                .into_iter()
                .filter_map(|id| self.jobs.get(&id))
                .find(|job| job.dto.mode == JobMode::Audio)
                .map(|job| job.dto.id)
                && let Some(owner_job) = self.jobs.get_mut(&owner)
            {
                if owner_job.playlist_path.is_none() {
                    owner_job.playlist_path = group_output.or(job.playlist_path);
                }
                if let Some(existing_id) = owner_job
                    .dto
                    .files
                    .iter()
                    .find(|existing| existing.kind == FileKind::Playlist)
                    .map(|existing| existing.id)
                {
                    let generation = owner_job.generation;
                    if let Some(existing) = owner_job.file_mut(existing_id) {
                        existing.status = file.status;
                        existing.phase = file.phase;
                        existing.independent_retry = true;
                        existing.generation = generation;
                    }
                    owner_job.insert_extra(existing_id, Extra::Playlist);
                } else {
                    file.id = next_file(owner_job);
                    file.generation = owner_job.generation;
                    file.independent_retry = true;
                    owner_job.insert_extra(file.id, Extra::Playlist);
                    owner_job.push_file(file);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_album_row(
    template: &Job,
    parent_id: u64,
    row_id: u64,
    index: usize,
    album: &str,
    positions: Vec<usize>,
    plan: &ResolvedResource,
    playlist: bool,
) -> Job {
    let tracks: Vec<_> = positions
        .iter()
        .map(|pos| plan.tracks[*pos].clone())
        .collect();
    let metadata = &tracks[0].album;
    let title = metadata["title"]
        .as_str()
        .filter(|title| !title.is_empty())
        .unwrap_or(&tracks[0].title)
        .to_owned();
    let edition = crate::qobuz::album_version(metadata);
    let artist = metadata["artist"]["name"]
        .as_str()
        .filter(|artist| !artist.is_empty())
        .map(str::to_owned);
    let total_tracks = tracks.first().and_then(|t| t.album_total_tracks());
    let scope = if playlist {
        ReleaseScope::Tracks(tracks.iter().map(|t| t.id.clone()).collect())
    } else {
        ReleaseScope::Full
    };
    let album_plan = Arc::new(ResolvedResource {
        title,
        edition,
        tracks,
        thumbnail_url: None,
        thumbnail: None,
    });
    let mut job = template.clone();
    if let Ok(link) = crate::qobuz::normalize_link(&format!("https://play.qobuz.com/album/{album}"))
    {
        job.link = link;
        job.dto.url.clone_from(&job.link.original_url);
    }
    job.dto.id = row_id;
    job.dto.resource_kind = ResourceKind::Album;
    job.row_order = (parent_id, index);
    job.album_row = true;
    job.release_id = Some(album.to_owned());
    job.release_artist = artist;
    job.release_total_tracks = total_tracks;
    job.release_scope = Some(scope);
    job.playlist = playlist.then_some(PlaylistMember {
        group: parent_id,
        positions,
    });
    job.cancel = CancellationToken::new();
    job.activity_at = None;
    apply_album_plan(&mut job, "Album", album_plan, None, None);
    hold_planned_job(&mut job);
    job
}
