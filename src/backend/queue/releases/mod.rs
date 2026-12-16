mod append;
mod enqueue;
mod job;
mod merge;

pub(in crate::queue) use job::{sort_job_files, update_release_subtitle};

use crate::{
    qobuz::{CanonicalResource, ResourceKey, ResourceKind},
    storage::Settings,
};
use std::collections::BTreeSet;

use crate::queue::{Job, JobMode, Queue};
use job::{SingleJobSpec, build_single_job};

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(in crate::queue) enum ReleaseScope {
    Full,
    Tracks(BTreeSet<String>),
}

impl ReleaseScope {
    pub(in crate::queue) fn union(&mut self, other: Self) {
        match (self, other) {
            (Self::Full, _) => {}
            (slot, Self::Full) => *slot = Self::Full,
            (Self::Tracks(existing), Self::Tracks(incoming)) => existing.extend(incoming),
        }
    }

    pub(in crate::queue) fn contains_track(&self, id: &str) -> bool {
        match self {
            Self::Full => true,
            Self::Tracks(ids) => ids.contains(id),
        }
    }

    pub(in crate::queue) fn track_ids(&self) -> Option<&BTreeSet<String>> {
        match self {
            Self::Full => None,
            Self::Tracks(ids) => Some(ids),
        }
    }
}

#[derive(Clone, Debug)]
pub struct QueueEntryRequest {
    pub link: CanonicalResource,
    pub release_id: Option<String>,
    pub album_title: Option<String>,
    pub album_artist: Option<String>,
    pub total_tracks: Option<usize>,
    pub search_origin: bool,
}

impl QueueEntryRequest {
    pub fn from_link(link: CanonicalResource) -> Self {
        let release_id = (link.key.kind == ResourceKind::Album).then(|| link.key.id.clone());
        Self {
            link,
            release_id,
            album_title: None,
            album_artist: None,
            total_tracks: None,
            search_origin: false,
        }
    }
}

pub(in crate::queue) fn compatible_release_settings(
    job: &Job,
    settings: &Settings,
    mode: JobMode,
) -> bool {
    job.playlist.is_none()
        && job.dto.mode == mode
        && job.settings.output == settings.output
        && job.settings.output_location == settings.output_location
}

pub(in crate::queue) fn effective_settings(
    settings: &Settings,
    quality_override: Option<u8>,
) -> Settings {
    let mut next = settings.clone();
    if let Some(quality) = quality_override {
        next.output.quality = quality;
    }
    next
}

impl Queue {
    pub fn is_duplicate_request(
        &self,
        key: &ResourceKey,
        release_id: Option<&str>,
        settings: &Settings,
    ) -> bool {
        let mode = JobMode::from_settings(settings);
        match key.kind {
            ResourceKind::Album => self.indexes.jobs_by_release(&key.id).iter().any(|id| {
                self.jobs.get(id).is_some_and(|job| {
                    job.playlist.is_none()
                        && job.release_id.as_deref() == Some(key.id.as_str())
                        && job.has_full_release()
                })
            }),
            ResourceKind::Track => self.is_duplicate_track_request(key, release_id, settings, mode),
            _ => !self.indexes.jobs_by_link(key).is_empty(),
        }
    }

    fn is_duplicate_track_request(
        &self,
        key: &ResourceKey,
        release_id: Option<&str>,
        settings: &Settings,
        mode: JobMode,
    ) -> bool {
        let link_match = self.indexes.jobs_by_link(key).iter().any(|id| {
            self.jobs
                .get(id)
                .is_some_and(|job| compatible_release_settings(job, settings, mode))
        });
        if link_match {
            return true;
        }
        let matches_track_in = |id: &u64| {
            self.jobs.get(id).is_some_and(|job| {
                compatible_release_settings(job, settings, mode)
                    && release_id.is_none_or(|album| job.release_id.as_deref() == Some(album))
                    && job.contains_track_id(&key.id)
            })
        };
        if let Some(album) = release_id {
            return self
                .indexes
                .jobs_by_release(album)
                .iter()
                .any(matches_track_in);
        }
        self.indexes
            .jobs_by_track(&key.id)
            .iter()
            .any(matches_track_in)
            || self
                .indexes
                .unresolved_full_releases()
                .iter()
                .any(matches_track_in)
    }

    pub(in crate::queue) fn find_compatible_release_job(
        &self,
        album_id: &str,
        settings: &Settings,
        mode: JobMode,
        exclude_id: Option<u64>,
    ) -> Option<u64> {
        self.indexes
            .jobs_by_release(album_id)
            .iter()
            .filter_map(|id| self.jobs.get(id))
            .filter(|job| {
                exclude_id.is_none_or(|excluded| job.dto.id != excluded)
                    && compatible_release_settings(job, settings, mode)
                    && job.release_id.as_deref() == Some(album_id)
            })
            .min_by_key(|job| job.row_order)
            .map(|job| job.dto.id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::queue) fn insert_single_job(
        &mut self,
        link: CanonicalResource,
        settings: &Settings,
        batch: u64,
        reason: &str,
        quality_override: Option<u8>,
        search_origin: bool,
        album_row: bool,
        release_id: Option<String>,
        release_scope: Option<ReleaseScope>,
        album_title: Option<String>,
        album_artist: Option<String>,
        total_tracks: Option<usize>,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let job = build_single_job(SingleJobSpec {
            id,
            link,
            settings,
            batch,
            reason,
            quality_override,
            search_origin,
            album_row,
            release_id,
            release_scope,
            album_title,
            album_artist,
            total_tracks,
        });
        self.jobs.insert(id, job);
        self.sync_job_indexes(id);
        id
    }
}
