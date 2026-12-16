pub(super) mod lyrics;
mod queries;
mod reconcile;
mod retry;
mod user;

pub use lyrics::retry_track_lyrics;
pub(in crate::queue) use reconcile::cancel;
pub(in crate::queue::actions) use reconcile::{missing_job, stale_plan};
pub(super) use retry::retryable_file;

use crate::{
    qobuz::{CanonicalResource, ResourceKind},
    storage::{DownloadMode, MaxConnections, Settings},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use super::{
    Batch, Job, Phase, Queue, QueueEntryRequest,
    releases::{ReleaseScope, effective_settings},
};

impl Queue {
    pub fn new_with_wake(settings: &Settings, wake: Arc<tokio::sync::Notify>) -> Self {
        Self {
            effective_mode: settings.download_mode,
            requested_mode: settings.download_mode,
            saved_limit: settings.max_connections,
            wake,
            ..Self::default()
        }
    }

    pub fn settings_saved(
        &mut self,
        settings: &Settings,
        apply_live: bool,
        recovery: &crate::recovery::Recovery,
    ) {
        let policy_changed = self.requested_mode != settings.download_mode
            || self.saved_limit != settings.max_connections;
        self.requested_mode = settings.download_mode;
        self.saved_limit = settings.max_connections;
        if self.admitted.is_empty() {
            self.effective_mode = self.requested_mode;
        }
        if apply_live {
            for job in self
                .jobs
                .values_mut()
                .filter(|job| job.phase != Phase::Finished)
            {
                job.settings.max_connections = self.saved_limit;
            }
            recovery.update_media_limits(self.saved_limit.limit());
        }
        if policy_changed || apply_live {
            self.changed();
        }
    }

    pub(super) fn admission_head(&self) -> Option<u64> {
        self.jobs
            .values()
            .filter(|job| job.phase != Phase::Finished)
            .min_by_key(|job| job.row_order)
            .map(|job| job.dto.id)
    }

    pub(super) fn ordered_jobs(&self) -> Vec<&Job> {
        let mut jobs: Vec<_> = self.jobs.values().collect();
        jobs.sort_unstable_by_key(|job| job.row_order);
        jobs
    }

    pub fn set_user_pause(&mut self, paused: bool, recovery: &crate::recovery::Recovery) {
        let next = paused && self.admission_head().is_some();
        if next != self.user_paused {
            self.user_paused = next;
            recovery.set_media_paused(next);
            self.changed();
        }
    }

    pub fn reset_idle_pause(&mut self, recovery: &crate::recovery::Recovery) {
        self.set_user_pause(self.user_paused, recovery);
    }

    pub(super) fn finish_admission(&mut self, id: u64, recovery: &crate::recovery::Recovery) {
        recovery.finish_media(id);
        self.admitted.remove(&id);
        if self.admitted.is_empty() && self.effective_mode != self.requested_mode {
            self.effective_mode = self.requested_mode;
            self.wake.notify_one();
        }
    }

    pub(super) fn live_limit(&self) -> Option<MaxConnections> {
        let mut queued = self
            .jobs
            .values()
            .filter(|job| job.phase != Phase::Finished);
        if self.effective_mode == DownloadMode::Sequential {
            let head = self
                .admitted
                .first()
                .and_then(|id| self.jobs.get(id))
                .or_else(|| queued.min_by_key(|job| job.row_order));
            return Some(head.map_or(self.saved_limit, |job| job.settings.max_connections));
        }
        let limit = queued
            .next()
            .map_or(self.saved_limit, |job| job.settings.max_connections);
        queued
            .all(|job| job.settings.max_connections == limit)
            .then_some(limit)
    }

    pub fn enqueue_requests(
        &mut self,
        requests: Vec<QueueEntryRequest>,
        settings: &Settings,
        reason: &str,
        quality_override: Option<u8>,
    ) {
        self.coalesce(|queue| {
            if !queue
                .enqueue_grouped(requests, settings, reason, quality_override)
                .is_empty()
            {
                queue.changed();
            }
        });
    }

    pub fn enqueue_search_grouped(
        &mut self,
        requests: Vec<QueueEntryRequest>,
        settings: &Settings,
        reason: &str,
        releases: HashSet<String>,
        track_parents: HashMap<String, String>,
    ) {
        self.coalesce(|queue| {
            let touched = queue.enqueue_grouped(requests, settings, reason, None);
            let parents = Arc::new(track_parents);
            let mut updated_ids = Vec::new();
            for job in queue.jobs.values_mut() {
                if job.link.key.kind == ResourceKind::Album
                    && releases.contains(&job.link.key.id)
                    && job.has_full_release()
                    && job.settings.output == settings.output
                    && job.settings.output_location == settings.output_location
                {
                    job.search_coverage = Some(parents.clone());
                    updated_ids.push(job.dto.id);
                }
            }
            for id in updated_ids {
                queue.sync_job_indexes(id);
            }
            let covered = queue.apply_search_coverage();
            if !touched.is_empty() || covered {
                queue.changed();
            }
        });
    }

    pub(super) fn insert(
        &mut self,
        links: Vec<CanonicalResource>,
        settings: &Settings,
        reason: &str,
        quality_override: Option<u8>,
    ) {
        if links.is_empty() {
            return;
        }
        let settings = effective_settings(settings, quality_override);
        self.next_batch += 1;
        let batch = self.next_batch;
        let ids = links
            .into_iter()
            .map(|link| {
                let is_album = link.key.kind == ResourceKind::Album;
                let release_id = is_album.then(|| link.key.id.clone());
                let release_scope = is_album.then_some(ReleaseScope::Full);
                self.insert_single_job(
                    link,
                    &settings,
                    batch,
                    reason,
                    quality_override,
                    false,
                    false,
                    release_id,
                    release_scope,
                    None,
                    None,
                    None,
                )
            })
            .collect();
        self.batches.insert(
            batch,
            Batch {
                jobs: ids,
                confirmation: None,
                planning: false,
            },
        );
    }
}

#[cfg(test)]
impl Queue {
    pub fn new(settings: &Settings) -> Self {
        Self::new_with_wake(settings, Arc::new(tokio::sync::Notify::new()))
    }

    pub fn enqueue(&mut self, links: Vec<CanonicalResource>, settings: &Settings, reason: &str) {
        self.enqueue_with_quality(links, settings, reason, None);
    }

    pub fn enqueue_with_quality(
        &mut self,
        links: Vec<CanonicalResource>,
        settings: &Settings,
        reason: &str,
        quality_override: Option<u8>,
    ) {
        self.insert(links, settings, reason, quality_override);
        self.changed();
    }

    pub fn enqueue_search(
        &mut self,
        links: Vec<CanonicalResource>,
        settings: &Settings,
        reason: &str,
        releases: HashSet<String>,
        track_parents: HashMap<String, String>,
    ) {
        let requests = links
            .into_iter()
            .map(|link| {
                let mut req = QueueEntryRequest::from_link(link);
                req.search_origin = true;
                req
            })
            .collect();
        self.enqueue_search_grouped(requests, settings, reason, releases, track_parents);
    }
}
