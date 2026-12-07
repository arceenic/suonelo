mod lyrics;
mod user;
use crate::{
    error::{AppError, Result},
    media::LyricsMode,
    qobuz::{CanonicalResource, ResourceKind},
    storage::{DownloadMode, MaxConnections, Settings},
};
pub use lyrics::retry_track_lyrics;
#[cfg(test)]
pub(super) use lyrics::retry_track_lyrics_with;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

use super::{
    Batch, Confirmation, Extra, FileDto, FileKind, FilePhase, Job, JobMode, Phase, Queue,
    QueueEntryRequest, Status, TrackLyricsDto, TrackLyricsState, is_pending_audio,
    releases::{ReleaseScope, effective_settings},
};

impl Queue {
    #[cfg(test)]
    pub fn new(settings: &Settings) -> Self {
        Self::new_with_wake(settings, Arc::new(tokio::sync::Notify::new()))
    }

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
    #[cfg(test)]
    pub fn enqueue(&mut self, links: Vec<CanonicalResource>, settings: &Settings, reason: &str) {
        self.enqueue_with_quality(links, settings, reason, None);
    }

    #[cfg(test)]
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

    pub fn enqueue_requests(
        &mut self,
        requests: Vec<QueueEntryRequest>,
        settings: &Settings,
        reason: &str,
        quality_override: Option<u8>,
    ) {
        if !self
            .enqueue_grouped(requests, settings, reason, quality_override)
            .is_empty()
        {
            self.changed();
        }
    }

    pub fn enqueue_search_grouped(
        &mut self,
        requests: Vec<QueueEntryRequest>,
        settings: &Settings,
        reason: &str,
        releases: HashSet<String>,
        track_parents: HashMap<String, String>,
    ) {
        self.enqueue_grouped(requests, settings, reason, None);
        let parents = Arc::new(track_parents);
        for job in self.jobs.values_mut() {
            if job.link.key.kind == ResourceKind::Album
                && releases.contains(&job.link.key.id)
                && job.has_full_release()
                && job.settings.output == settings.output
                && job.settings.output_location == settings.output_location
            {
                job.search_coverage = Some(parents.clone());
            }
        }
        self.apply_search_coverage();
        self.changed();
    }

    #[cfg(test)]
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

    pub(super) fn apply_search_coverage(&mut self) -> bool {
        if !self.jobs.values().any(|job| job.search_coverage.is_some()) {
            return false;
        }
        let mut removed = BTreeSet::new();
        for parent in self.jobs.values() {
            let Some(parents) = &parent.search_coverage else {
                continue;
            };
            if !matches!(parent.phase, Phase::Eligible | Phase::Active)
                || parent.only_file.is_some()
                || parent.dto.mode != JobMode::Audio
            {
                continue;
            }
            let Some(plan) = &parent.plan else {
                continue;
            };
            for (id, child) in &self.jobs {
                if child.link.key.kind != ResourceKind::Track
                    || !matches!(
                        child.phase,
                        Phase::Waiting | Phase::Planning | Phase::Held | Phase::Eligible
                    )
                    || child
                        .dto
                        .files
                        .iter()
                        .any(|file| file.status == Status::Completed)
                    || child.settings.output_location != parent.settings.output_location
                    || child.settings.output != parent.settings.output
                    || !child.pinned.is_empty()
                {
                    continue;
                }
                let track_id = &child.link.key.id;
                if parents
                    .get(track_id)
                    .is_some_and(|album| album != &parent.link.key.id)
                {
                    continue;
                }
                if plan
                    .tracks
                    .iter()
                    .any(|track| &track.id == track_id && track.unavailable.is_none())
                {
                    removed.insert(*id);
                }
            }
        }
        let changed = !removed.is_empty();
        let mut batches = BTreeSet::new();
        for id in removed {
            if let Some(job) = self.jobs.remove(&id) {
                job.cancel.cancel();
                batches.insert(job.batch);
            }
        }
        for batch in batches {
            self.reconsider(batch);
        }
        changed
    }
    pub fn retry(
        &mut self,
        id: u64,
        settings: &Settings,
        reason: &str,
        selected_file: Option<u64>,
    ) -> Result<()> {
        let job = self.jobs.get_mut(&id).ok_or_else(missing_job)?;
        if selected_file.is_none() && job.can_retry_drive() {
            job.drive_retry
                .extend(job.blocked_destination.iter().cloned());
            job.drive_retry
                .extend(job.active_drive_blocks.iter().cloned());
            self.wake.notify_one();
            return Ok(());
        }
        if job.running || job.phase != Phase::Finished {
            return Err(AppError::invalid(
                "queue",
                "Wait for the current attempt to finish before retrying.",
            ));
        }
        if let Some(file) = selected_file {
            if !job.dto.files.iter().any(|item| {
                item.id == file && item.independent_retry && item.status != Status::Completed
            }) {
                return Err(AppError::invalid(
                    "queue",
                    "This item has no independent retry action.",
                ));
            }
        } else if job.dto.status == Status::Completed && !job.has_unfinished_files() {
            return Err(AppError::invalid(
                "queue",
                "Use Download again to start a fresh attempt.",
            ));
        }
        job.playlist_only_status = selected_file
            .filter(|id| {
                matches!(job.extras.get(id), Some(Extra::Playlist)) && job.playlist.is_some()
            })
            .map(|_| (job.dto.status, job.dto.reason.clone()));
        self.next_batch += 1;
        job.batch = self.next_batch;
        job.generation += 1;
        job.phase = Phase::Waiting;
        job.settings = compatible_settings(job, settings);
        job.cancel = CancellationToken::new();
        job.only_file = selected_file;
        job.retrying = true;
        job.replacements.clear();
        job.approved_replacement = None;
        job.drive_retry
            .extend(job.blocked_destination.iter().cloned());
        job.artwork_failures.clear();
        job.dto.status = Status::Queued;
        job.dto.reason = Some(reason.into());
        let lyrics_mode = job.settings.output.lyrics_mode;
        for file in &mut job.dto.files {
            file.replacement_token = None;
            let selected = selected_file.map_or_else(|| retryable_file(file), |id| id == file.id);
            if selected {
                file.status = Status::Queued;
                file.phase = FilePhase::Queued;
                file.progress = Some(0);
                file.generation = job.generation;
                file.attempt = 0;
                file.received_bytes = 0;
                file.total_bytes = None;
                file.final_size_bytes = None;
                file.reason = None;
                file.conflict_path = None;
                if file.kind == FileKind::Audio {
                    file.lyrics =
                        (lyrics_mode != LyricsMode::Off).then(|| TrackLyricsDto::pending(None));
                }
            }
        }
        reset_retry_lyrics(job);
        self.batches.insert(
            job.batch,
            Batch {
                jobs: vec![id],
                confirmation: None,
                planning: false,
            },
        );
        self.changed();
        Ok(())
    }

    pub fn approve_replacement(
        &mut self,
        job_id: u64,
        file_id: u64,
        token: &str,
        settings: &Settings,
        reason: &str,
    ) -> Result<()> {
        let job = self.jobs.get(&job_id).ok_or_else(missing_job)?;
        let approval = job
            .replacements
            .get(&file_id)
            .filter(|approval| {
                approval.token == token
                    && job.search_origin
                    && job.settings.output == settings.output
                    && job.settings.output_location == settings.output_location
            })
            .ok_or_else(|| {
                AppError::invalid(
                    "queue",
                    "The replacement offer is stale. Retry the track to verify the current file.",
                )
            })?
            .clone();
        self.retry(job_id, settings, reason, Some(file_id))?;
        self.jobs
            .get_mut(&job_id)
            .expect("retried job")
            .approved_replacement = Some((file_id, approval));
        Ok(())
    }

    pub(super) fn reconsider(&mut self, batch_id: u64) {
        let Some(batch) = self.batches.get_mut(&batch_id) else {
            return;
        };
        if batch.planning {
            return;
        }
        let jobs = &batch.jobs;
        let held = || {
            jobs.iter()
                .filter_map(|id| self.jobs.get(id))
                .filter(|job| job.batch == batch_id && job.phase == Phase::Held)
        };
        if jobs.iter().filter_map(|id| self.jobs.get(id)).any(|job| {
            job.batch == batch_id && matches!(job.phase, Phase::Waiting | Phase::Planning)
        }) {
            return;
        }
        let tracks = held()
            .filter(|job| job.dto.mode == JobMode::Audio)
            .map(|job| {
                job.dto
                    .files
                    .iter()
                    .filter(|file| is_pending_audio(job, file))
                    .count()
            })
            .sum::<usize>();
        let mut pdfs = BTreeSet::new();
        for job in held().filter(|job| job.dto.mode == JobMode::Booklet) {
            if let Some(plan) = &job.plan {
                for (id, extra) in &job.extras {
                    if let Extra::Booklet { track, source, .. } = extra
                        && job.only_file.is_none_or(|selected| *id == selected)
                        && job
                            .dto
                            .files
                            .iter()
                            .any(|file| file.id == *id && file.status != Status::Completed)
                    {
                        pdfs.insert((plan.tracks[*track].album_id.as_str(), source.id.as_str()));
                    }
                }
            }
        }
        let (count, unit) = if tracks >= 100 || pdfs.len() < 100 {
            (tracks, "tracks")
        } else {
            (pdfs.len(), "pdfs")
        };
        batch.confirmation = if count >= 100 {
            Some(Confirmation {
                id: batch_id,
                plan_revision: self.revision + 1,
                track_count: count,
                unit,
            })
        } else {
            for id in jobs {
                if let Some(job) = self
                    .jobs
                    .get_mut(id)
                    .filter(|j| j.batch == batch_id && j.phase == Phase::Held)
                {
                    job.phase = Phase::Eligible;
                    job.dto.reason = Some("Waiting to start.".into());
                }
            }
            None
        };
    }
}

pub(super) fn cancel(job: &mut Job) {
    job.suspended = false;
    job.cancel.cancel();
    job.pending_additions = None;
    job.resolving_additions = false;
    job.phase = Phase::Finished;
    (job.dto.status, job.dto.reason) = job
        .playlist_only_status
        .take()
        .unwrap_or((Status::Cancelled, Some("Cancelled.".into())));
    for file in &mut job.dto.files {
        if matches!(
            file.status,
            Status::Downloading | Status::Queued | Status::Retrying
        ) {
            file.status = Status::Cancelled;
            file.phase = FilePhase::Cancelled;
            file.reason = Some("Cancelled.".into());
        }
        if file.kind == FileKind::Audio
            && file
                .lyrics
                .as_ref()
                .is_some_and(|lyrics| lyrics.state == TrackLyricsState::Pending)
        {
            file.lyrics = None;
        }
    }
}

pub(super) fn compatible_settings(job: &Job, current: &Settings) -> Settings {
    let mut next = current.clone();
    next.output.booklet_only = job.dto.mode == JobMode::Booklet;
    next.output.limited_to_album_releases = job.settings.output.limited_to_album_releases;
    next.output.smart_discography = job.settings.output.smart_discography;
    next.output.lyrics_mode = job.settings.output.lyrics_mode;
    next.output.download_cover_art = job.settings.output.download_cover_art;
    next.output.create_playlist = job.settings.output.create_playlist;
    if let Some(quality) = job.quality_override {
        next.output.quality = quality;
    }
    next
}

pub(super) fn retryable_file(file: &FileDto) -> bool {
    !matches!(file.status, Status::Completed | Status::Unavailable)
}

pub(super) fn missing_job() -> AppError {
    AppError::invalid("queue", "This job is no longer in the queue.")
}
pub(super) fn stale_plan() -> AppError {
    AppError::new(
        "stale_plan",
        "queue",
        "The submission changed. Review the current count.",
        true,
    )
}

fn reset_retry_lyrics(job: &mut Job) {
    let reset_lyrics: Vec<_> = job
        .dto
        .files
        .iter()
        .filter(|file| file.kind == FileKind::Lyrics && file.status == Status::Queued)
        .filter_map(|lrc| match job.extras.get(&lrc.id) {
            Some(Extra::Lyrics { track, .. }) => Some((job.audio_file_id(*track), lrc.id)),
            _ => None,
        })
        .collect();
    for (audio_id, lrc_id) in reset_lyrics {
        if let Some(audio) = job
            .dto
            .files
            .iter_mut()
            .find(|file| file.id == audio_id && file.kind == FileKind::Audio)
        {
            audio.lyrics = Some(TrackLyricsDto::pending(Some(lrc_id)));
        }
    }
}
