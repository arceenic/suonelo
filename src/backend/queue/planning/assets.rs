use crate::{
    media::{self, DeliveredQuality},
    qobuz::ResolvedResource,
};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
};

use super::{fallback_sequence, item, next_file};
use crate::queue::{
    Extra, FileKind, Job, JobMode, Status, mark_file_unavailable, prune_orphan_extras,
    runner::{file_error, update_file},
    scheduler::RunTask,
};

type PlannedAsset = (FileKind, String, Option<u32>, usize, Extra, PathBuf);

struct ExistingAssets {
    artwork_by_album: HashMap<String, u64>,
    booklet_by_key: HashMap<(String, String), u64>,
}

impl ExistingAssets {
    fn from_job(job: &Job, plan: &ResolvedResource) -> Self {
        let mut artwork_by_album = HashMap::new();
        let mut booklet_by_key = HashMap::new();
        for (&id, extra) in &job.extras {
            match extra {
                Extra::Artwork { track, .. } => {
                    artwork_by_album.insert(plan.tracks[*track].album_id.clone(), id);
                }
                Extra::Booklet { track, source, .. } => {
                    booklet_by_key.insert(
                        (plan.tracks[*track].album_id.clone(), source.id.clone()),
                        id,
                    );
                }
                _ => {}
            }
        }
        Self {
            artwork_by_album,
            booklet_by_key,
        }
    }

    fn find(&self, plan: &ResolvedResource, extra: &Extra) -> Option<u64> {
        match extra {
            Extra::Artwork { track, .. } => self
                .artwork_by_album
                .get(&plan.tracks[*track].album_id)
                .copied(),
            Extra::Booklet { track, source, .. } => self
                .booklet_by_key
                .get(&(plan.tracks[*track].album_id.clone(), source.id.clone()))
                .copied(),
            _ => None,
        }
    }
}

pub(in crate::queue) fn plan_assets(job: &mut Job, task: &RunTask) {
    plan_assets_for(job, task, None);
}

pub(in crate::queue) fn plan_assets_for(job: &mut Job, task: &RunTask, album: Option<&str>) {
    let proposed = proposed_assets(job, task, album);
    let existing_map = ExistingAssets::from_job(job, &task.plan);
    let mut relevant = BTreeSet::new();
    for (kind, title, disc, index, extra, asset_root) in proposed {
        let id = sync_planned_asset(
            job,
            task,
            &existing_map,
            (kind, title, disc, index, extra, asset_root),
        );
        relevant.insert(id);
    }
    if let Some(album) = album {
        mark_missing_album_assets(job, task, album, &relevant);
        return;
    }
    job.retain_files(|file| {
        matches!(
            file.kind,
            FileKind::Audio | FileKind::Lyrics | FileKind::Playlist
        ) || relevant.contains(&file.id)
            || file.status == Status::Completed
    });
    prune_orphan_extras(job);
}

fn sync_planned_asset(
    job: &mut Job,
    task: &RunTask,
    existing_map: &ExistingAssets,
    asset: PlannedAsset,
) -> u64 {
    let (kind, title, disc, index, mut extra, asset_root) = asset;
    let id = existing_map.find(&task.plan, &extra).unwrap_or_else(|| {
        let id = next_file(job);
        job.push_file(item(id, kind, title, &task.plan.tracks[index], disc));
        id
    });
    if let Some(Extra::Artwork {
        basename: previous,
        final_target: true,
        ..
    }) = job.extras.get(&id)
        && let Extra::Artwork { basename, .. } = &mut extra
    {
        basename.clone_from(previous);
    }
    if matches!(
        job.extras.get(&id),
        Some(Extra::Artwork {
            final_target: false,
            ..
        })
    ) && matches!(
        &extra,
        Extra::Artwork {
            final_target: true,
            ..
        }
    ) {
        let generation = job.generation;
        if let Some(row) = job
            .file_mut(id)
            .filter(|row| row.status == Status::Unavailable)
        {
            *row = item(
                id,
                FileKind::Artwork,
                "Cover artwork".into(),
                &task.plan.tracks[index],
                None,
            );
            row.generation = generation;
        }
    }
    if let Extra::Artwork {
        track, directory, ..
    } = &extra
        && let Some(error) = job
            .artwork_failures
            .get(&(task.plan.tracks[*track].album_id.clone(), directory.clone()))
            .cloned()
    {
        update_file(job, id, |file| {
            if file.status == Status::Queued {
                file_error(file, error);
            }
        });
    }
    if job
        .file(id)
        .is_some_and(|file| file.status != Status::Completed)
    {
        job.asset_roots.insert(id, asset_root);
        job.insert_extra(id, extra);
    }
    id
}

fn mark_missing_album_assets(job: &mut Job, task: &RunTask, album: &str, relevant: &BTreeSet<u64>) {
    let unavailable_ids: Vec<u64> = job
        .extras
        .iter()
        .filter_map(|(&id, extra)| {
            (!relevant.contains(&id)
                && matches!(extra, Extra::Artwork { track, .. } | Extra::Booklet { track, .. }
                    if task.plan.tracks[*track].album_id == album))
            .then_some(id)
        })
        .collect();
    for id in unavailable_ids {
        if let Some(file) = job.file_mut(id)
            && file.status == Status::Queued
        {
            mark_file_unavailable(file, "This file has no verified output folder.");
        }
    }
}

pub(in crate::queue) fn refresh_cover_warnings(
    job: &mut Job,
    plan: &ResolvedResource,
    album: &str,
) {
    let Some(directory) = job
        .pinned
        .get(album)
        .and_then(|layout| layout.cover_dir.as_ref())
    else {
        return;
    };
    let count = job
        .missing_embedded
        .iter()
        .filter(|index| plan.tracks[**index].album_id == album)
        .count();
    let reason = (count > 0).then(|| {
        if count == 1 {
            "1 finalized track still lacks embedded artwork.".into()
        } else {
            format!("{count} finalized tracks still lack embedded artwork.")
        }
    });
    for file in &mut job.dto.files {
        if file.status == Status::Completed
            && matches!(job.extras.get(&file.id), Some(Extra::Artwork { track, directory: path, .. })
                if plan.tracks[*track].album_id == album && path == directory)
        {
            file.reason.clone_from(&reason);
        }
    }
}

fn proposed_assets(job: &Job, task: &RunTask, album: Option<&str>) -> Vec<PlannedAsset> {
    let mut cover_albums = BTreeSet::new();
    let mut booklet_dirs = BTreeSet::new();
    let mut proposed = Vec::new();
    let requested = DeliveredQuality::requested(task.settings.output.quality);
    for (index, track) in task.plan.tracks.iter().enumerate() {
        if track.unavailable.is_some() || album.is_some_and(|album| track.album_id != album) {
            continue;
        }
        let pinned = job.pinned.get(&track.album_id);
        let Ok((_, layout)) = media::plan_output(
            &task.root,
            &task.settings.output,
            track,
            &requested,
            pinned,
            fallback_sequence(&task.plan, index),
        ) else {
            continue;
        };
        let directory = layout.cover_dir.clone().unwrap_or_default();
        if job.dto.mode == JobMode::Audio
            && task.settings.output.download_cover_art
            && cover_albums.insert(track.album_id.as_str())
        {
            proposed.push((
                FileKind::Artwork,
                "Cover artwork".to_owned(),
                None,
                index,
                Extra::Artwork {
                    track: index,
                    directory,
                    basename: task.settings.output.cover_filename.clone(),
                    final_target: pinned.is_some(),
                },
                layout.album_root.clone(),
            ));
        }
        if booklet_dirs.insert((track.album_id.as_str(), layout.album_root.clone())) {
            for source in media::resolve_booklets(&track.album, task.settings.output.safe_mode) {
                proposed.push((
                    FileKind::Booklet,
                    source.name.clone(),
                    None,
                    index,
                    Extra::Booklet {
                        track: index,
                        directory: layout.album_root.clone(),
                        source,
                    },
                    layout.album_root.clone(),
                ));
            }
        }
    }
    proposed
}
