use super::{cancel, missing_job, retry::compatible_settings, stale_plan};
use crate::{
    error::{AppError, Result},
    media::LyricsMode,
    storage::Settings,
};
use std::collections::BTreeSet;
use tokio_util::sync::CancellationToken;

use crate::queue::{
    ClearReport, FileKind, Job, JobMode, Phase, Queue, Status, TrackLyricsDto,
    planning::{apply_album_plan, plan_file_rows},
    releases::update_release_subtitle,
};

impl Queue {
    pub fn download_again(&mut self, id: u64, settings: &Settings, reason: &str) -> Result<()> {
        let job = self.jobs.get(&id).ok_or_else(missing_job)?;
        if job.phase != Phase::Finished || job.running {
            return Err(AppError::invalid("queue", "This job has not finished."));
        }
        let link = job.link.clone();
        let album_plan = job.album_row.then(|| job.plan.clone()).flatten();
        let release_id = job.release_id.clone();
        let release_scope = job.release_scope.clone();
        let release_total_tracks = job.release_total_tracks;
        let release_artist = job.release_artist.clone();
        let thumb = job.dto.thumbnail.clone();
        self.coalesce(|queue| {
            queue.insert(vec![link], settings, reason, None);
            let inserted_id = queue.next_id;
            if let Some(plan) = album_plan
                && let Some(job) = queue.jobs.get_mut(&inserted_id)
            {
                job.album_row = true;
                job.release_id = release_id;
                job.release_scope = release_scope;
                job.release_total_tracks = release_total_tracks;
                job.release_artist = release_artist;
                apply_album_plan(job, "Album", plan, None, thumb);
                queue.sync_job_indexes(inserted_id);
            }
            queue.changed();
        });
        Ok(())
    }

    pub fn cancel(&mut self, id: u64, remove: bool) -> Result<()> {
        let job = self.jobs.get_mut(&id).ok_or_else(missing_job)?;
        if !remove && job.phase == Phase::Finished {
            return Err(AppError::invalid("queue", "This job has already finished."));
        }
        let batch = job.batch;
        cancel(job);
        self.coalesce(|queue| {
            if remove {
                queue.remove_job_row(id);
            }
            queue.reconsider(batch);
            queue.changed();
        });
        Ok(())
    }

    pub fn clear_downloads(&mut self) -> ClearReport {
        self.coalesce(|queue| {
            let before = queue.jobs.len();
            let mut affected = BTreeSet::new();
            let removed: Vec<_> = queue
                .jobs
                .values()
                .filter(|job| job.phase != Phase::Active)
                .map(|job| (job.dto.id, job.batch))
                .collect();
            for (id, batch) in removed {
                if let Some(job) = queue.jobs.get(&id) {
                    job.cancel.cancel();
                }
                affected.insert(batch);
                queue.remove_job_row(id);
            }
            queue.batches.retain(|id, batch| {
                if affected.contains(id) {
                    batch.confirmation = None;
                }
                batch
                    .jobs
                    .retain(|job_id| queue.jobs.get(job_id).is_some_and(|job| job.batch == *id));
                !batch.jobs.is_empty()
            });
            for id in affected {
                queue.reconsider(id);
            }
            let report = ClearReport {
                removed: before - queue.jobs.len(),
                protected: queue.jobs.len(),
            };
            if report.removed > 0 {
                queue.changed();
            }
            report
        })
    }

    pub fn account_changed(&mut self, reason: &str, cancel_active: bool) {
        let mut modified = false;
        let mut reindex_ids = Vec::new();
        for (id, job) in &mut self.jobs {
            if cancel_active {
                if job.approved_replacement.is_some()
                    || !job.replacements.is_empty()
                    || job.dto.files.iter().any(|f| f.replacement_token.is_some())
                {
                    modified = true;
                }
                job.approved_replacement = None;
                job.replacements.clear();
                for file in &mut job.dto.files {
                    file.replacement_token = None;
                }
            }
            match job.phase {
                Phase::Active if cancel_active => {
                    cancel(job);
                    modified = true;
                }
                Phase::Waiting | Phase::Held | Phase::Eligible | Phase::Planning => {
                    if job.phase == Phase::Planning {
                        job.cancel.cancel();
                        job.cancel = CancellationToken::new();
                        job.generation += 1;
                        job.running = false;
                    }
                    job.phase = Phase::Waiting;
                    job.dto.status = Status::Queued;
                    job.dto.reason = Some(reason.into());
                    if !job.retrying && !job.album_row {
                        job.plan = None;
                        job.sync_plan_index();
                        job.dto.files.clear();
                        job.sync_file_index();
                        job.extras.clear();
                        job.lyrics_by_track.clear();
                        reindex_ids.push(*id);
                    }
                    modified = true;
                }
                _ => (),
            }
        }
        for id in reindex_ids {
            self.sync_job_indexes(id);
        }
        for batch in self.batches.values_mut() {
            if batch.confirmation.take().is_some() {
                modified = true;
            }
        }
        if modified {
            self.changed();
        }
    }

    pub fn apply(&mut self, ids: Option<Vec<u64>>, settings: &Settings) {
        let mut changed_batches = BTreeSet::new();
        let mut reindex_ids = Vec::new();
        let mut modified = false;
        for (id, job) in &mut self.jobs {
            if !matches!(job.phase, Phase::Active | Phase::Finished)
                && ids.as_ref().is_none_or(|ids| ids.contains(id))
            {
                if apply_job_settings(job, settings, &mut changed_batches) {
                    reindex_ids.push(*id);
                }
                modified = true;
            }
        }
        for id in reindex_ids {
            self.sync_job_indexes(id);
        }
        hold_affected_batches(self, changed_batches);
        if modified {
            self.changed();
        }
    }

    pub fn decide(&mut self, id: u64, plan_revision: u64, decision: bool) -> Result<()> {
        let batch = self.batches.get_mut(&id).ok_or_else(stale_plan)?;
        if !batch
            .confirmation
            .as_ref()
            .is_some_and(|plan| plan.plan_revision == plan_revision)
        {
            return Err(stale_plan());
        }
        batch.confirmation = None;
        for job_id in &batch.jobs {
            let Some(job) = self.jobs.get_mut(job_id).filter(|job| job.batch == id) else {
                continue;
            };
            if decision {
                if job.phase == Phase::Held {
                    job.phase = Phase::Eligible;
                    job.dto.reason = Some("Waiting to start.".into());
                }
            } else {
                cancel(job);
            }
        }
        self.changed();
        Ok(())
    }

    pub fn shutdown(&mut self) {
        let had_entries =
            !self.jobs.is_empty() || !self.batches.is_empty() || !self.playlists.is_empty();
        for job in self.jobs.values_mut() {
            job.cancel.cancel();
        }
        self.jobs.clear();
        self.batches.clear();
        self.playlists.clear();
        self.indexes.clear();
        if had_entries {
            self.changed();
        }
    }
}

fn apply_job_settings(
    job: &mut Job,
    settings: &Settings,
    changed_batches: &mut BTreeSet<u64>,
) -> bool {
    let mut next = if job.retrying {
        compatible_settings(job, settings)
    } else {
        settings.clone()
    };
    next.output.quality = settings.output.quality;
    job.quality_override = None;
    let mut needs_reindex = false;
    if !job.retrying
        && (JobMode::from_settings(&next) != job.dto.mode
            || (!job.album_row
                && (next.output.limited_to_album_releases
                    != job.settings.output.limited_to_album_releases
                    || next.output.smart_discography != job.settings.output.smart_discography)))
    {
        changed_batches.insert(job.batch);
        job.cancel.cancel();
        job.cancel = CancellationToken::new();
        job.generation += 1;
        job.running = false;
        job.extras.clear();
        job.lyrics_by_track.clear();
        job.dto.files.clear();
        job.sync_file_index();
        job.dto.mode = JobMode::from_settings(&next);
        if job.album_row {
            job.settings = next.clone();
            if let Some(plan) = job.plan.clone() {
                plan_file_rows(job, &plan);
                update_release_subtitle(job);
            }
        } else {
            job.plan = None;
            job.sync_plan_index();
            needs_reindex = true;
        }
        job.phase = Phase::Waiting;
        job.dto.status = Status::Queued;
        job.dto.reason = Some("Waiting to refresh the submission plan.".into());
    }
    job.settings = next;
    let pending_lyrics =
        (job.settings.output.lyrics_mode != LyricsMode::Off).then(|| TrackLyricsDto::pending(None));
    for file in &mut job.dto.files {
        if file.kind == FileKind::Audio && file.status == Status::Queued {
            file.lyrics.clone_from(&pending_lyrics);
        }
    }
    needs_reindex
}

fn hold_affected_batches(queue: &mut Queue, changed_batches: BTreeSet<u64>) {
    for batch_id in changed_batches {
        if let Some(batch) = queue.batches.get_mut(&batch_id) {
            batch.confirmation = None;
            for id in &batch.jobs {
                if let Some(job) = queue
                    .jobs
                    .get_mut(id)
                    .filter(|job| job.batch == batch_id && job.phase == Phase::Eligible)
                {
                    job.phase = Phase::Held;
                    job.dto.reason = Some("Waiting for the submission plan.".into());
                }
            }
        }
    }
}

#[cfg(test)]
impl Queue {
    pub(crate) fn mark_active_for_test(&mut self, id: u64) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.phase = Phase::Active;
        }
    }
}
