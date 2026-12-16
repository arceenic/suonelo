use super::{FilePhase, Job, Phase, Queue, Status};
use tokio_util::sync::CancellationToken;

impl Queue {
    pub(crate) fn wake_connection_failed(&mut self) {
        let mut modified = false;
        let reason = "Wake recovery is waiting for the network. Choose Retry connection.";
        for job in self
            .jobs
            .values_mut()
            .filter(|job| job.suspended && job.phase != Phase::Finished)
        {
            if job.dto.reason.as_deref() != Some(reason) {
                job.dto.reason = Some(reason.into());
                modified = true;
            }
        }
        if modified {
            self.changed();
        }
    }

    pub(crate) fn suspend(&mut self) {
        self.suspended = true;
        let mut modified = false;
        for batch in self.batches.values_mut() {
            if batch.planning {
                batch.planning = false;
                modified = true;
            }
        }
        for job in self
            .jobs
            .values_mut()
            .filter(|job| job.phase != Phase::Finished)
        {
            if !job.suspended {
                job.suspended = true;
                modified = true;
            }
            if job.running {
                job.cancel.cancel();
                modified = true;
            }
            let reason = "Suspended while the computer sleeps.";
            if job.dto.reason.as_deref() != Some(reason) {
                job.dto.reason = Some(reason.into());
                modified = true;
            }
        }
        if modified {
            self.changed();
        }
    }

    pub(crate) fn resume(&mut self) {
        if !self.suspended {
            return;
        }
        self.suspended = false;
        let mut modified = false;
        for job in self
            .jobs
            .values_mut()
            .filter(|job| job.suspended && !job.running && job.phase != Phase::Finished)
        {
            resume_job(job);
            modified = true;
        }
        if modified {
            self.changed();
        }
    }

    pub(super) fn finish_suspended(&mut self, id: u64) {
        let Some(job) = self.jobs.get_mut(&id) else {
            return;
        };
        job.running = false;
        job.resolving_additions = false;
        job.active_drive_blocks.clear();
        job.dto.drive_blocked = false;
        if job.phase == Phase::Finished {
            job.suspended = false;
            return;
        } // Explicit user cancel wins after completion cleanup.
        reset_interrupted(job);
        job.phase = if job.plan.is_some() {
            Phase::Eligible
        } else {
            Phase::Waiting
        };
        if !self.suspended {
            resume_job(job);
        }
        self.changed();
    }
}

fn reset_interrupted(job: &mut Job) {
    for file in &mut job.dto.files {
        if matches!(file.status, Status::Downloading | Status::Retrying) {
            file.status = Status::Queued;
            file.phase = FilePhase::Queued;
            file.progress = Some(0);
            file.received_bytes = 0;
            file.total_bytes = None;
            file.reason = Some("Interrupted by sleep; restarting this file safely.".into());
        }
    }
}

fn resume_job(job: &mut Job) {
    job.suspended = false;
    job.cancel = CancellationToken::new();
    job.generation += 1;
    reset_interrupted(job);
    job.dto.status = Status::Queued;
    job.dto.reason = Some("Waiting to resume after sleep.".into());
    for file in &mut job.dto.files {
        file.generation = job.generation;
    }
}
