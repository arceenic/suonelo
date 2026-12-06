use crate::{
    app::App,
    qobuz::{Credentials, ResourceKind},
    storage::DownloadMode,
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::queue::{
    Extra, Job, JobMode, Phase, Queue, Status, drive_full_reason, is_pending_audio,
    planning::{configure_lyrics, plan_assets},
};

use super::RunTask;
pub(in crate::queue) fn select_run_tasks(
    app: &Arc<App>,
    queue: &mut Queue,
    account: &Credentials,
    epoch: u64,
    interval: Duration,
    valid_dirs: &HashSet<PathBuf>,
) -> Option<RunTask> {
    let mode = queue.effective_mode;
    let sequential = mode == DownloadMode::Sequential;
    if queue.suspended
        || queue.user_paused
        || mode != queue.requested_mode
        || (sequential && !queue.admitted.is_empty())
    {
        return None;
    }
    queue.queue_playlist_exports();
    if queue
        .last_start
        .is_some_and(|last| last.elapsed() < interval)
    {
        return None;
    }
    let head = queue.admission_head();
    let candidates: Vec<_> = queue
        .ordered_jobs()
        .into_iter()
        .filter(|job| {
            job.phase == Phase::Eligible
                && !job.running
                && !job.suspended
                && (!sequential || head == Some(job.dto.id))
        })
        .map(|job| job.dto.id)
        .collect();
    let overlaps = active_releases(queue, &candidates);
    let mut changed = false;
    let mut task = None;
    for id in candidates {
        let job = queue.jobs.get_mut(&id).expect("candidate job");
        let (candidate, updated) = prepare_candidate(app, job, valid_dirs, overlaps.as_ref());
        changed |= updated;
        let Some(candidate) = candidate else {
            continue;
        };
        let Some(start) = start_candidate(app, job, account, epoch, mode, candidate) else {
            continue;
        };
        queue.admitted.insert(start.id);
        app.qobuz.recovery().admit_media(
            start.id,
            sequential,
            start.settings.max_connections.limit(),
        );
        task = Some(start);
        queue.last_start = Some(Instant::now());
        changed = true;
        break;
    }
    if changed {
        queue.changed();
    }
    task
}

struct Candidate {
    root: PathBuf,
    audio: Vec<usize>,
    audio_file_ids: HashMap<usize, u64>,
}

fn active_releases(queue: &Queue, candidates: &[u64]) -> Option<HashSet<String>> {
    candidates
        .iter()
        .any(|id| {
            queue
                .jobs
                .get(id)
                .is_some_and(|job| job.search_coverage.is_some())
        })
        .then(|| {
            queue
                .jobs
                .values()
                .filter(|job| {
                    job.phase == Phase::Active || (job.running && job.phase == Phase::Finished)
                })
                .filter_map(|job| job.plan.as_ref())
                .flat_map(|plan| plan.tracks.iter().map(|track| track.album_id.clone()))
                .collect()
        })
}

fn prepare_candidate(
    app: &App,
    job: &mut Job,
    valid_dirs: &HashSet<PathBuf>,
    overlaps: Option<&HashSet<String>>,
) -> (Option<Candidate>, bool) {
    if job.search_coverage.is_some()
        && overlaps.is_some_and(|releases| releases.contains(&job.link.key.id))
    {
        return (
            None,
            set_waiting(job, "Waiting for an overlapping transfer to finish."),
        );
    }
    let Some(root) = available_root(app, job, valid_dirs) else {
        return (
            None,
            set_waiting(
                job,
                "The saved destination is missing. Choose a folder and apply it to pending jobs.",
            ),
        );
    };
    let mut audio: Vec<_> = job
        .dto
        .files
        .iter()
        .filter(|file| is_pending_audio(job, file))
        .filter_map(|file| job.audio_track_index(file.id))
        .collect();
    audio.sort_unstable();
    let audio_file_ids = audio
        .iter()
        .map(|&index| (index, job.audio_file_id(index)))
        .collect();
    let destinations = write_destinations(job, &root, &audio);
    let blocked = destinations
        .iter()
        .map(|path| {
            app.qobuz
                .recovery()
                .drive_blocked(path)
                .map(|drive| (path.to_owned(), drive))
        })
        .collect::<Option<Vec<_>>>()
        .and_then(|blocked| blocked.into_iter().next());
    if let Some((path, drive)) = blocked {
        let changed = set_waiting(job, &drive_full_reason(&drive)) || !job.dto.drive_blocked;
        job.dto.drive_blocked = true;
        job.blocked_destination = Some(path);
        return (None, changed);
    }
    let changed = job.dto.drive_blocked;
    job.dto.drive_blocked = false;
    (
        Some(Candidate {
            root,
            audio,
            audio_file_ids,
        }),
        changed,
    )
}

fn set_waiting(job: &mut Job, reason: &str) -> bool {
    let changed = job.dto.reason.as_deref() != Some(reason);
    job.dto.reason = Some(reason.into());
    changed
}

fn available_root(app: &App, job: &Job, valid_dirs: &HashSet<PathBuf>) -> Option<PathBuf> {
    job.settings
        .destination(&app.root)
        .filter(|root| valid_dirs.contains(root))
        .or_else(|| {
            let plan = job.plan.as_ref()?;
            let pinned = plan
                .tracks
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    let id = job.audio_file_id(*index);
                    job.dto
                        .files
                        .iter()
                        .any(|file| is_pending_audio(job, file) && file.id == id)
                })
                .map(|(_, track)| job.pinned.get(&track.album_id))
                .collect::<Option<Vec<_>>>()?;
            pinned
                .iter()
                .all(|layout| valid_dirs.contains(&layout.album_root))
                .then(|| {
                    pinned
                        .first()
                        .copied()
                        .or_else(|| job.pinned.values().next())
                        .map(|layout| layout.album_root.clone())
                })
                .flatten()
        })
}

fn start_candidate(
    app: &App,
    job: &mut Job,
    account: &Credentials,
    epoch: u64,
    mode: DownloadMode,
    candidate: Candidate,
) -> Option<RunTask> {
    let plan = job.plan.clone()?;
    let admission = app.lifecycle.admission()?;
    if !app.lifecycle.queue_ready(epoch) {
        return None;
    }
    let (cycle, cancel) = app.lifecycle.bind(&job.cancel, &app.stop, &app.tasks)?;
    if cycle != admission.cycle {
        cancel.cancel();
        return None;
    }
    job.phase = Phase::Active;
    job.running = true;
    job.dto.status = Status::Downloading;
    job.dto.reason = None;
    job.blocked_destination = None;
    configure_lyrics(job, &plan);
    job.playlist_reserved = job.link.key.kind == ResourceKind::Playlist
        && job.dto.mode == JobMode::Audio
        && job.only_file.is_none()
        && job.settings.output.create_playlist
        && !candidate.audio.is_empty()
        && !job
            .extras
            .values()
            .any(|extra| matches!(extra, Extra::Playlist));
    let mut settings = job.settings.clone();
    if account.access_mode.is_preview() {
        settings.output.quality = 1;
    }
    let start = RunTask {
        id: job.dto.id,
        generation: job.generation,
        settings,
        root: candidate.root,
        plan,
        cancel,
        audio: candidate.audio,
        audio_file_ids: candidate.audio_file_ids,
        only_file: job.only_file,
        account_epoch: epoch,
        lifecycle_cycle: cycle,
        suspend: admission.cancel,
        search_origin: job.search_origin,
        kind: job.link.key.kind,
        replacement: job.approved_replacement.take(),
        mode,
    };
    if start.only_file.is_none()
        || !start.audio.is_empty()
        || start.only_file.is_some_and(|id| {
            matches!(
                job.extras.get(&id),
                Some(Extra::Artwork { .. } | Extra::Booklet { .. })
            )
        })
    {
        plan_assets(job, &start);
    }
    Some(start)
}

pub(in crate::queue) fn write_destinations(
    job: &Job,
    root: &Path,
    audio: &[usize],
) -> Vec<PathBuf> {
    let mut destinations = BTreeSet::new();
    if let Some(plan) = &job.plan {
        for index in audio {
            destinations.insert(
                job.pinned
                    .get(&plan.tracks[*index].album_id)
                    .map_or(root, |layout| layout.album_root.as_path())
                    .to_owned(),
            );
        }
        for (id, extra) in &job.extras {
            if job.only_file.is_some_and(|selected| selected != *id)
                || !job
                    .dto
                    .files
                    .iter()
                    .any(|file| file.id == *id && file.status != Status::Completed)
            {
                continue;
            }
            let path = match extra {
                Extra::Artwork { track, .. } | Extra::Booklet { track, .. } => job
                    .pinned
                    .get(&plan.tracks[*track].album_id)
                    .map_or(root, |layout| layout.album_root.as_path()),
                Extra::Lyrics { audio, .. } => audio.parent().unwrap_or(root),
                Extra::Playlist => job
                    .playlist_path
                    .as_deref()
                    .and_then(Path::parent)
                    .unwrap_or(root),
            };
            destinations.insert(path.to_owned());
        }
    }
    if job.link.key.kind == ResourceKind::Playlist && job.settings.output.create_playlist {
        destinations.insert(
            job.playlist_path
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(root)
                .to_owned(),
        );
    }
    if destinations.is_empty() {
        destinations.insert(root.to_owned());
    }
    destinations.into_iter().collect()
}
