use super::{Extra, FileDto, Job, Queue, releases::ReleaseScope};
use crate::qobuz::ResourceKey;
use std::collections::{BTreeSet, HashMap, HashSet};

struct IndexedJobKeys {
    link: ResourceKey,
    release_id: Option<String>,
    tracks: Vec<String>,
    search_coverage: bool,
    unresolved_full: bool,
}

#[derive(Default)]
pub(super) struct QueueIndexes {
    by_link: HashMap<ResourceKey, Vec<u64>>,
    by_release: HashMap<String, Vec<u64>>,
    by_track: HashMap<String, Vec<u64>>,
    search_parents: BTreeSet<u64>,
    unresolved_full: BTreeSet<u64>,
    indexed: HashMap<u64, IndexedJobKeys>,
}

impl QueueIndexes {
    pub(super) fn index_job(&mut self, job: &Job) {
        let id = job.dto.id;
        self.unindex_job(id);

        let mut seen_tracks = HashSet::new();
        for scope in [&job.release_scope, &job.pending_additions]
            .into_iter()
            .flatten()
        {
            if let ReleaseScope::Tracks(ids) = scope {
                for track_id in ids {
                    seen_tracks.insert(track_id.clone());
                }
            }
        }
        if let Some(plan) = &job.plan {
            for track in &plan.tracks {
                seen_tracks.insert(track.id.clone());
            }
        }

        let link = job.link.key.clone();
        push_unique(&mut self.by_link, link.clone(), id);

        let release_id = job.release_id.clone();
        if let Some(album_id) = &release_id {
            push_unique(&mut self.by_release, album_id.clone(), id);
        }

        let tracks: Vec<String> = seen_tracks.into_iter().collect();
        for track_id in &tracks {
            push_unique(&mut self.by_track, track_id.clone(), id);
        }

        let search_coverage = job.search_coverage.is_some();
        if search_coverage {
            self.search_parents.insert(id);
        }

        let unresolved_full = job.plan.is_none() && job.has_full_release();
        if unresolved_full {
            self.unresolved_full.insert(id);
        }

        self.indexed.insert(
            id,
            IndexedJobKeys {
                link,
                release_id,
                tracks,
                search_coverage,
                unresolved_full,
            },
        );
    }

    pub(super) fn unindex_job(&mut self, id: u64) {
        let Some(prev) = self.indexed.remove(&id) else {
            return;
        };
        remove_id(&mut self.by_link, &prev.link, id);
        if let Some(album_id) = &prev.release_id {
            remove_id(&mut self.by_release, album_id, id);
        }
        for track_id in &prev.tracks {
            remove_id(&mut self.by_track, track_id, id);
        }
        if prev.search_coverage {
            self.search_parents.remove(&id);
        }
        if prev.unresolved_full {
            self.unresolved_full.remove(&id);
        }
    }

    pub(super) fn clear(&mut self) {
        self.by_link.clear();
        self.by_release.clear();
        self.by_track.clear();
        self.search_parents.clear();
        self.unresolved_full.clear();
        self.indexed.clear();
    }

    pub(super) fn jobs_by_link(&self, key: &ResourceKey) -> &[u64] {
        self.by_link.get(key).map_or(&[], Vec::as_slice)
    }

    pub(super) fn jobs_by_release(&self, release_id: &str) -> &[u64] {
        self.by_release.get(release_id).map_or(&[], Vec::as_slice)
    }

    pub(super) fn jobs_by_track(&self, track_id: &str) -> &[u64] {
        self.by_track.get(track_id).map_or(&[], Vec::as_slice)
    }

    pub(super) fn search_parents(&self) -> &BTreeSet<u64> {
        &self.search_parents
    }

    pub(super) fn unresolved_full_releases(&self) -> &BTreeSet<u64> {
        &self.unresolved_full
    }
}

fn push_unique<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Vec<u64>>, key: K, id: u64) {
    let ids = map.entry(key).or_default();
    if !ids.contains(&id) {
        ids.push(id);
    }
}

fn remove_id<K: Eq + std::hash::Hash>(map: &mut HashMap<K, Vec<u64>>, key: &K, id: u64) {
    if let Some(ids) = map.get_mut(key) {
        ids.retain(|existing| *existing != id);
        if ids.is_empty() {
            map.remove(key);
        }
    }
}

impl Queue {
    pub(super) fn sync_job_indexes(&mut self, id: u64) {
        if let Some(job) = self.jobs.get(&id) {
            self.indexes.index_job(job);
        } else {
            self.indexes.unindex_job(id);
        }
    }

    pub(super) fn remove_job_entry(&mut self, id: u64) -> Option<Job> {
        self.indexes.unindex_job(id);
        self.jobs.remove(&id)
    }
}

impl Job {
    pub(super) fn sync_file_index(&mut self) {
        self.file_index.clear();
        for (idx, file) in self.dto.files.iter().enumerate() {
            self.file_index.insert(file.id, idx);
        }
    }

    pub(super) fn sync_audio_index(&mut self) {
        self.audio_track_by_file_id.clear();
        for (&track, &file_id) in &self.audio_file_ids {
            self.audio_track_by_file_id.insert(file_id, track);
        }
    }

    pub(super) fn sync_plan_index(&mut self) {
        self.plan_track_ids.clear();
        if let Some(plan) = &self.plan {
            self.plan_track_ids
                .extend(plan.tracks.iter().map(|t| t.id.clone()));
        }
    }

    pub(super) fn file(&self, id: u64) -> Option<&FileDto> {
        if let Some(&idx) = self.file_index.get(&id)
            && let Some(file) = self.dto.files.get(idx)
            && file.id == id
        {
            return Some(file);
        }
        self.dto.files.iter().find(|file| file.id == id)
    }

    pub(super) fn file_mut(&mut self, id: u64) -> Option<&mut FileDto> {
        if let Some(&idx) = self.file_index.get(&id)
            && self.dto.files.get(idx).is_some_and(|file| file.id == id)
        {
            return self.dto.files.get_mut(idx);
        }
        self.sync_file_index();
        let &idx = self.file_index.get(&id)?;
        self.dto.files.get_mut(idx)
    }

    pub(super) fn push_file(&mut self, file: FileDto) {
        let idx = self.dto.files.len();
        let id = file.id;
        self.dto.files.push(file);
        self.file_index.insert(id, idx);
    }

    pub(super) fn retain_files(&mut self, f: impl FnMut(&FileDto) -> bool) {
        self.dto.files.retain(f);
        self.sync_file_index();
    }

    pub(super) fn insert_extra(&mut self, id: u64, extra: Extra) {
        if let Extra::Lyrics { track, .. } = &extra {
            self.lyrics_by_track.insert(*track, id);
        }
        self.extras.insert(id, extra);
    }
}
