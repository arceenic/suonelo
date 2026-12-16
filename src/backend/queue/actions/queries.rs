use super::missing_job;
use crate::error::{AppError, Result};
use std::path::{Path, PathBuf};

use crate::queue::{
    CloseSummary, FileKind, Phase, Queue, Status, TrackLyricsSource, planning::lyric_file,
};

impl Queue {
    pub fn release_folder_evidence(
        &self,
        job_id: u64,
    ) -> Result<Vec<crate::release_folder::Evidence>> {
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
            .and_then(|job| job.file(file_id))
            .and_then(|file| file.conflict_path.clone())
            .ok_or_else(|| AppError::invalid("queue", "This file has no recorded conflict path."))
    }

    pub fn pending(&self) -> bool {
        !self.admitted.is_empty()
            || !self.ready_playlist_exports().is_empty()
            || self
                .jobs
                .values()
                .any(|job| job.phase != Phase::Finished || job.running)
    }

    pub fn close_summary(&self) -> CloseSummary {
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
        CloseSummary {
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

    pub fn track_lyrics_source(&self, job_id: u64, file_id: u64) -> Result<TrackLyricsSource> {
        let job = self.jobs.get(&job_id).ok_or_else(missing_job)?;
        let file = job
            .file(file_id)
            .filter(|file| file.kind == FileKind::Audio)
            .ok_or_else(|| {
                AppError::invalid("lyrics", "This audio track is no longer in the queue.")
            })?;
        if file.status != Status::Completed {
            return Err(AppError::invalid(
                "lyrics",
                "Download this track before previewing lyrics.",
            ));
        }
        let audio_path = file
            .path
            .clone()
            .ok_or_else(|| AppError::invalid("lyrics", "The downloaded audio path is missing."))?;
        let sidecar_path = file
            .lyrics
            .as_ref()
            .and_then(|lyrics| lyrics.path.as_deref())
            .map(PathBuf::from)
            .or_else(|| {
                let index = job.audio_track_index(file_id)?;
                let lrc_id = lyric_file(job, index)?;
                job.file(lrc_id)
                    .filter(|lrc| lrc.status == Status::Completed)
                    .and_then(|lrc| lrc.path.clone())
            });
        let track = job
            .audio_track_index(file_id)
            .and_then(|index| job.plan.as_ref()?.tracks.get(index));
        let track_id = track
            .map(|track| track.id.clone())
            .unwrap_or_else(|| file_id.to_string());
        let title = track
            .map(|track| track.title.clone())
            .unwrap_or_else(|| file.title.clone());
        let artist = track
            .and_then(|track| {
                track.track["performer"]["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .or_else(|| track.album_artist())
            })
            .or_else(|| job.release_artist.clone())
            .unwrap_or_default();
        Ok(TrackLyricsSource {
            track_id,
            title,
            artist,
            audio_path,
            sidecar_path,
        })
    }
}

/// Lexical containment check; filesystem canonicalization remains outside the queue lock.
fn recorded_contains(path: &Path, root: &Path) -> bool {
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
