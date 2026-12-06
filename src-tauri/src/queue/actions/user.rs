use crate::{
    error::{AppError, Result},
    media::LyricsMode,
    storage::Settings,
};
use std::{collections::BTreeSet, path::PathBuf};
use tokio_util::sync::CancellationToken;

use crate::queue::{
    ClearReport, FileKind, JobMode, Phase, Queue, Status, TrackLyricsDto,
    planning::{apply_album_plan, plan_file_rows},
    releases::update_release_subtitle,
};

use super::{cancel, compatible_settings, missing_job, stale_plan};
impl Queue {
    pub fn release_folder_evidence(
        &self,
        job_id: u64,
    ) -> Result<Vec<crate::release_folder::Evidence>> {
        // Lexical only: filesystem canonicalization remains outside the queue lock.
        fn recorded_contains(path: &std::path::Path, root: &std::path::Path) -> bool {
            #[cfg(windows)]
            {
                use std::path::{Component, Prefix};
                let mut path = path.components();
                let mut root = root.components();
                let same_prefix = match (path.next(), root.next()) {
                    (Some(Component::Prefix(a)), Some(Component::Prefix(b))) => {
                        match (a.kind(), b.kind()) {
                            (
                                Prefix::Disk(a) | Prefix::VerbatimDisk(a),
                                Prefix::Disk(b) | Prefix::VerbatimDisk(b),
                            ) => a.eq_ignore_ascii_case(&b),
                            (
                                Prefix::UNC(a, s) | Prefix::VerbatimUNC(a, s),
                                Prefix::UNC(b, t) | Prefix::VerbatimUNC(b, t),
                            ) => {
                                a.as_encoded_bytes()
                                    .eq_ignore_ascii_case(b.as_encoded_bytes())
                                    && s.as_encoded_bytes()
                                        .eq_ignore_ascii_case(t.as_encoded_bytes())
                            }
                            (a, b) => a == b,
                        }
                    }
                    (a, b) => a == b,
                };
                same_prefix && root.all(|part| path.next() == Some(part))
            }
            #[cfg(not(windows))]
            {
                path.starts_with(root)
            }
        }

        let job = self.jobs.get(&job_id).ok_or_else(missing_job)?;
        Ok(job
            .dto
            .files
            .iter()
            .filter(|file| {
                file.kind == job.dto.mode.primary_file() && file.status == Status::Completed
            })
            .filter_map(|file| {
                let path = file.path.as_ref()?;
                let root = job
                    .asset_roots
                    .get(&file.id)
                    .or_else(|| {
                        let index = job.audio_track_index(file.id)?;
                        let track = job.plan.as_ref()?.tracks.get(index)?;
                        job.pinned
                            .get(&track.album_id)
                            .map(|layout| &layout.album_root)
                    })
                    .or_else(|| {
                        let roots = job
                            .pinned
                            .values()
                            .filter(|layout| recorded_contains(path, &layout.album_root))
                            .collect::<Vec<_>>();
                        (roots.len() == 1).then(|| &roots[0].album_root)
                    })?;
                Some(crate::release_folder::Evidence {
                    path: path.clone(),
                    root: root.clone(),
                })
            })
            .collect())
    }

    pub fn conflict_path(&self, job_id: u64, file_id: u64) -> Result<PathBuf> {
        self.jobs
            .get(&job_id)
            .and_then(|job| job.dto.files.iter().find(|file| file.id == file_id))
            .and_then(|file| file.conflict_path.clone())
            .ok_or_else(|| AppError::invalid("queue", "This file has no recorded conflict path."))
    }

    pub fn download_again(&mut self, id: u64, settings: &Settings, reason: &str) -> Result<()> {
        let job = self.jobs.get(&id).ok_or_else(missing_job)?;
        if job.phase != Phase::Finished || job.running {
            return Err(AppError::invalid("queue", "This job has not finished."));
        }
        let album_plan = job.album_row.then(|| job.plan.clone()).flatten();
        let release_id = job.release_id.clone();
        let release_scope = job.release_scope.clone();
        let release_total_tracks = job.release_total_tracks;
        let release_artist = job.release_artist.clone();
        let thumb = job.dto.thumbnail.clone();
        self.insert(vec![job.link.clone()], settings, reason, None);
        if let Some(plan) = album_plan {
            let job = self.jobs.get_mut(&self.next_id).unwrap();
            job.album_row = true;
            job.release_id = release_id;
            job.release_scope = release_scope;
            job.release_total_tracks = release_total_tracks;
            job.release_artist = release_artist;
            apply_album_plan(job, "Album", plan, None, thumb);
        }
        self.changed();
        Ok(())
    }

    pub fn cancel(&mut self, id: u64, remove: bool) -> Result<()> {
        let job = self.jobs.get_mut(&id).ok_or_else(missing_job)?;
        if !remove && job.phase == Phase::Finished {
            return Err(AppError::invalid("queue", "This job has already finished."));
        }
        let batch = job.batch;
        cancel(job);
        if remove {
            self.remove_job_row(id);
        }
        self.reconsider(batch);
        self.changed();
        Ok(())
    }

    pub fn clear_downloads(&mut self) -> ClearReport {
        let before = self.jobs.len();
        let mut affected = BTreeSet::new();
        let removed: Vec<_> = self
            .jobs
            .values()
            .filter(|job| job.phase != Phase::Active)
            .map(|job| (job.dto.id, job.batch))
            .collect();
        for (id, batch) in removed {
            self.jobs[&id].cancel.cancel();
            affected.insert(batch);
            self.remove_job_row(id);
        }
        self.batches.retain(|id, batch| {
            if affected.contains(id) {
                batch.confirmation = None;
            }
            batch
                .jobs
                .retain(|job_id| self.jobs.get(job_id).is_some_and(|job| job.batch == *id));
            !batch.jobs.is_empty()
        });
        for id in affected {
            self.reconsider(id);
        }
        let report = ClearReport {
            removed: before - self.jobs.len(),
            protected: self.jobs.len(),
        };
        if report.removed > 0 {
            self.changed();
        }
        report
    }

    pub fn pending(&self) -> bool {
        !self.admitted.is_empty()
            || !self.ready_playlist_exports().is_empty()
            || self
                .jobs
                .values()
                .any(|job| job.phase != Phase::Finished || job.running)
    }

    pub fn close_summary(&self) -> crate::queue::CloseSummary {
        let mut active_jobs = 0;
        let mut queued_jobs = 0;
        let mut active_transfers = 0;
        for job in self.jobs.values() {
            if matches!(job.phase, Phase::Active | Phase::Planning)
                || (job.phase == Phase::Finished && job.running)
            {
                active_jobs += 1;
            } else if matches!(job.phase, Phase::Waiting | Phase::Held | Phase::Eligible) {
                queued_jobs += 1;
            }
            active_transfers += job
                .dto
                .files
                .iter()
                .filter(|file| matches!(file.status, Status::Downloading | Status::Retrying))
                .count();
        }
        crate::queue::CloseSummary {
            pending: self.pending(),
            active_jobs,
            queued_jobs,
            active_transfers,
        }
    }

    pub fn active(&self) -> bool {
        !self.admitted.is_empty()
            || self
                .jobs
                .values()
                .any(|job| matches!(job.phase, Phase::Planning | Phase::Active))
    }

    #[cfg(test)]
    pub(crate) fn mark_active_for_test(&mut self, id: u64) {
        if let Some(job) = self.jobs.get_mut(&id) {
            job.phase = Phase::Active;
        }
    }

    pub fn account_changed(&mut self, reason: &str, cancel_active: bool) {
        for job in self.jobs.values_mut() {
            if cancel_active {
                job.approved_replacement = None;
                job.replacements.clear();
                for file in &mut job.dto.files {
                    file.replacement_token = None;
                }
            }
            match job.phase {
                Phase::Active if cancel_active => cancel(job),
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
                        job.dto.files.clear();
                        job.extras.clear();
                    }
                }
                _ => (),
            }
        }
        for batch in self.batches.values_mut() {
            batch.confirmation = None;
        }
        self.changed();
    }

    pub fn apply(&mut self, ids: Option<Vec<u64>>, settings: &Settings) {
        let mut changed_batches = BTreeSet::new();
        for (id, job) in &mut self.jobs {
            if !matches!(job.phase, Phase::Active | Phase::Finished)
                && ids.as_ref().is_none_or(|ids| ids.contains(id))
            {
                let mut next = if job.retrying {
                    compatible_settings(job, settings)
                } else {
                    settings.clone()
                };
                next.output.quality = settings.output.quality;
                job.quality_override = None;
                if !job.retrying
                    && (JobMode::from_settings(&next) != job.dto.mode
                        || (!job.album_row
                            && (next.output.limited_to_album_releases
                                != job.settings.output.limited_to_album_releases
                                || next.output.smart_discography
                                    != job.settings.output.smart_discography)))
                {
                    changed_batches.insert(job.batch);
                    job.cancel.cancel();
                    job.cancel = CancellationToken::new();
                    job.generation += 1;
                    job.running = false;
                    job.extras.clear();
                    job.dto.files.clear();
                    job.dto.mode = JobMode::from_settings(&next);
                    if job.album_row {
                        job.settings = next.clone();
                        if let Some(plan) = job.plan.clone() {
                            plan_file_rows(job, &plan);
                            update_release_subtitle(job);
                        }
                    } else {
                        job.plan = None;
                    }
                    job.phase = Phase::Waiting;
                    job.dto.status = Status::Queued;
                    job.dto.reason = Some("Waiting to refresh the submission plan.".into());
                }
                job.settings = next;
                let pending_lyrics = (job.settings.output.lyrics_mode != LyricsMode::Off)
                    .then(|| TrackLyricsDto::pending(None));
                for file in &mut job.dto.files {
                    if file.kind == FileKind::Audio && file.status == Status::Queued {
                        file.lyrics.clone_from(&pending_lyrics);
                    }
                }
            }
        }
        for batch_id in changed_batches {
            if let Some(batch) = self.batches.get_mut(&batch_id) {
                batch.confirmation = None;
                for id in &batch.jobs {
                    if let Some(job) = self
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
        self.changed();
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
        for job in self.jobs.values_mut() {
            job.cancel.cancel();
        }
        self.jobs.clear();
        self.batches.clear();
        self.changed();
    }
}
