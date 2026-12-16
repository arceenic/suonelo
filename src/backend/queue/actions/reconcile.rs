use crate::{
    error::AppError,
    qobuz::{ResourceKey, ResourceKind},
};
use std::collections::BTreeSet;

use super::super::{
    Confirmation, Extra, FileKind, FilePhase, Job, JobMode, Phase, Queue, Status, TrackLyricsState,
    is_pending_audio,
};

impl Queue {
    pub(in crate::queue) fn apply_search_coverage(&mut self) -> bool {
        let parents: Vec<u64> = self.indexes.search_parents().iter().copied().collect();
        if parents.is_empty() {
            return false;
        }
        let mut removed = BTreeSet::new();
        for parent_id in parents {
            self.collect_covered_tracks(parent_id, &mut removed);
        }
        if removed.is_empty() {
            return false;
        }
        let mut batches = BTreeSet::new();
        for id in removed {
            if let Some(job) = self.remove_job_entry(id) {
                job.cancel.cancel();
                batches.insert(job.batch);
            }
        }
        for batch in batches {
            self.reconsider(batch);
        }
        true
    }

    fn collect_covered_tracks(&self, parent_id: u64, removed: &mut BTreeSet<u64>) {
        let Some(parent) = self.jobs.get(&parent_id) else {
            return;
        };
        let Some(parents) = &parent.search_coverage else {
            return;
        };
        if !matches!(parent.phase, Phase::Eligible | Phase::Active)
            || parent.only_file.is_some()
            || parent.dto.mode != JobMode::Audio
        {
            return;
        }
        let Some(plan) = &parent.plan else {
            return;
        };
        for track in &plan.tracks {
            if track.unavailable.is_some()
                || parents
                    .get(&track.id)
                    .is_some_and(|album| album != &parent.link.key.id)
            {
                continue;
            }
            let key = ResourceKey {
                kind: ResourceKind::Track,
                id: track.id.clone(),
            };
            for &child_id in self.indexes.jobs_by_link(&key) {
                let Some(child) = self.jobs.get(&child_id) else {
                    continue;
                };
                if is_coverable_track_job(child, parent) {
                    removed.insert(child_id);
                }
            }
        }
    }

    pub(in crate::queue) fn reconsider(&mut self, batch_id: u64) {
        let Some(batch) = self.batches.get(&batch_id) else {
            return;
        };
        if batch.planning {
            return;
        }
        let jobs = batch.jobs.clone();
        if jobs.iter().filter_map(|id| self.jobs.get(id)).any(|job| {
            job.batch == batch_id && matches!(job.phase, Phase::Waiting | Phase::Planning)
        }) {
            return;
        }
        let (count, unit) = self.count_held_items(batch_id, &jobs);
        let confirmation = if count >= 100 {
            Some(Confirmation {
                id: batch_id,
                plan_revision: self.revision + 1,
                track_count: count,
                unit,
            })
        } else {
            for id in &jobs {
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
        if let Some(batch) = self.batches.get_mut(&batch_id) {
            batch.confirmation = confirmation;
        }
    }

    fn count_held_items(&self, batch_id: u64, jobs: &[u64]) -> (usize, &'static str) {
        let held = || {
            jobs.iter()
                .filter_map(|id| self.jobs.get(id))
                .filter(|job| job.batch == batch_id && job.phase == Phase::Held)
        };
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
                            .file(*id)
                            .is_some_and(|file| file.status != Status::Completed)
                        && let Some(t) = plan.tracks.get(*track)
                    {
                        pdfs.insert((t.album_id.as_str(), source.id.as_str()));
                    }
                }
            }
        }
        if tracks >= 100 || pdfs.len() < 100 {
            (tracks, "tracks")
        } else {
            (pdfs.len(), "pdfs")
        }
    }
}

fn is_coverable_track_job(child: &Job, parent: &Job) -> bool {
    child.link.key.kind == ResourceKind::Track
        && matches!(
            child.phase,
            Phase::Waiting | Phase::Planning | Phase::Held | Phase::Eligible
        )
        && !child
            .dto
            .files
            .iter()
            .any(|file| file.status == Status::Completed)
        && child.settings.output_location == parent.settings.output_location
        && child.settings.output == parent.settings.output
        && child.pinned.is_empty()
}

pub(in crate::queue) fn cancel(job: &mut Job) {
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

pub(in crate::queue::actions) fn missing_job() -> AppError {
    AppError::invalid("queue", "This job is no longer in the queue.")
}

pub(in crate::queue::actions) fn stale_plan() -> AppError {
    AppError::new(
        "stale_plan",
        "queue",
        "The submission changed. Review the current count.",
        true,
    )
}
