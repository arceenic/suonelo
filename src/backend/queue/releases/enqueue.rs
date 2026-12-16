use crate::{
    qobuz::{CanonicalResource, ResourceKind, normalize_link},
    storage::Settings,
};
use std::collections::{BTreeSet, HashMap};
use tokio_util::sync::CancellationToken;

use super::{
    QueueEntryRequest, ReleaseScope, effective_settings,
    merge::{detach_from_batch, filter_needed_scope, union_pending},
    update_release_subtitle,
};
use crate::queue::{Batch, Job, JobMode, Phase, Queue, Status};

enum GroupedEntry {
    Release {
        album_id: String,
        link: CanonicalResource,
        scope: ReleaseScope,
        album_title: Option<String>,
        album_artist: Option<String>,
        total_tracks: Option<usize>,
        search_origin: bool,
    },
    Standalone(QueueEntryRequest),
}

struct ReleaseAddition {
    album_id: String,
    link: CanonicalResource,
    scope: ReleaseScope,
    album_title: Option<String>,
    album_artist: Option<String>,
    total_tracks: Option<usize>,
    search_origin: bool,
}

fn release_request_parts(request: &QueueEntryRequest) -> Option<(String, ReleaseScope)> {
    match request.link.key.kind {
        ResourceKind::Album => Some((request.link.key.id.clone(), ReleaseScope::Full)),
        ResourceKind::Track => Some((
            request.release_id.clone()?,
            ReleaseScope::Tracks(BTreeSet::from([request.link.key.id.clone()])),
        )),
        _ => None,
    }
}

fn merge_release_slot(entry: &mut GroupedEntry, incoming: ReleaseAddition) {
    let GroupedEntry::Release {
        scope: existing_scope,
        album_title,
        album_artist,
        total_tracks,
        search_origin,
        ..
    } = entry
    else {
        return;
    };
    existing_scope.union(incoming.scope);
    if album_title.is_none() {
        *album_title = incoming.album_title;
    }
    if album_artist.is_none() {
        *album_artist = incoming.album_artist;
    }
    if total_tracks.is_none() {
        *total_tracks = incoming.total_tracks;
    }
    *search_origin |= incoming.search_origin;
}

fn group_requests(requests: Vec<QueueEntryRequest>) -> Vec<GroupedEntry> {
    let mut grouped: Vec<GroupedEntry> = Vec::new();
    let mut release_slots: HashMap<String, usize> = HashMap::new();

    for request in requests {
        let Some((album_id, scope)) = release_request_parts(&request) else {
            grouped.push(GroupedEntry::Standalone(request));
            continue;
        };
        let link = if request.link.key.kind == ResourceKind::Album {
            request.link
        } else {
            normalize_link(&format!("https://play.qobuz.com/album/{album_id}"))
                .unwrap_or(request.link)
        };
        let addition = ReleaseAddition {
            album_id: album_id.clone(),
            link,
            scope,
            album_title: request.album_title,
            album_artist: request.album_artist,
            total_tracks: request.total_tracks,
            search_origin: request.search_origin,
        };
        if let Some(&slot) = release_slots.get(&album_id) {
            if let Some(entry) = grouped.get_mut(slot) {
                merge_release_slot(entry, addition);
            }
            continue;
        }
        release_slots.insert(album_id, grouped.len());
        grouped.push(GroupedEntry::Release {
            album_id: addition.album_id,
            link: addition.link,
            scope: addition.scope,
            album_title: addition.album_title,
            album_artist: addition.album_artist,
            total_tracks: addition.total_tracks,
            search_origin: addition.search_origin,
        });
    }
    grouped
}

fn apply_release_metadata(job: &mut Job, incoming: &ReleaseAddition) {
    job.search_origin |= incoming.search_origin;
    if job.release_artist.is_none() {
        job.release_artist.clone_from(&incoming.album_artist);
    }
    if job.release_total_tracks.is_none() {
        job.release_total_tracks = incoming.total_tracks;
    }
    if job.plan.is_none()
        && job.dto.title == job.dto.url
        && let Some(title) = incoming
            .album_title
            .as_ref()
            .filter(|t| !t.trim().is_empty())
    {
        job.dto.title.clone_from(title);
    }
    match &mut job.release_scope {
        Some(existing) => existing.union(incoming.scope.clone()),
        None => job.release_scope = Some(incoming.scope.clone()),
    }
}

fn reset_job_for_scope(job: &mut Job, new_batch: u64, reason: &str) -> Option<u64> {
    let old_batch = (job.batch != new_batch).then_some(job.batch);
    job.batch = new_batch;
    job.generation += 1;
    job.cancel = CancellationToken::new();
    job.only_file = None;
    job.phase = Phase::Waiting;
    job.dto.status = Status::Queued;
    job.dto.reason = Some(reason.into());
    old_batch
}

impl Queue {
    pub fn enqueue_grouped(
        &mut self,
        requests: Vec<QueueEntryRequest>,
        settings: &Settings,
        reason: &str,
        quality_override: Option<u8>,
    ) -> Vec<u64> {
        if requests.is_empty() {
            return Vec::new();
        }
        let settings = effective_settings(settings, quality_override);
        let mode = JobMode::from_settings(&settings);
        let grouped = group_requests(requests);

        self.next_batch += 1;
        let batch = self.next_batch;
        let mut batch_jobs = Vec::new();
        let mut touched_jobs = Vec::new();
        let mut reconsidered = BTreeSet::new();

        for entry in grouped {
            self.enqueue_grouped_entry(
                entry,
                &settings,
                mode,
                batch,
                reason,
                quality_override,
                &mut batch_jobs,
                &mut touched_jobs,
                &mut reconsidered,
            );
        }

        if !batch_jobs.is_empty() {
            self.batches.insert(
                batch,
                Batch {
                    jobs: batch_jobs,
                    confirmation: None,
                    planning: false,
                },
            );
        }
        for old_batch in reconsidered {
            self.reconsider(old_batch);
        }
        touched_jobs
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_grouped_entry(
        &mut self,
        entry: GroupedEntry,
        settings: &Settings,
        mode: JobMode,
        batch: u64,
        reason: &str,
        quality_override: Option<u8>,
        batch_jobs: &mut Vec<u64>,
        touched_jobs: &mut Vec<u64>,
        reconsidered: &mut BTreeSet<u64>,
    ) {
        match entry {
            GroupedEntry::Release {
                album_id,
                link,
                scope,
                album_title,
                album_artist,
                total_tracks,
                search_origin,
            } => {
                if let Some(target_id) =
                    self.find_compatible_release_job(&album_id, settings, mode, None)
                {
                    let addition = ReleaseAddition {
                        album_id,
                        link,
                        scope,
                        album_title,
                        album_artist,
                        total_tracks,
                        search_origin,
                    };
                    let (needs_batch, old_batch) =
                        self.merge_scope_into_job(target_id, addition, batch, reason);
                    if let Some(old) = old_batch {
                        reconsidered.insert(old);
                    }
                    if needs_batch {
                        batch_jobs.push(target_id);
                    }
                    touched_jobs.push(target_id);
                    return;
                }
                let id = self.insert_single_job(
                    link,
                    settings,
                    batch,
                    reason,
                    quality_override,
                    search_origin,
                    true,
                    Some(album_id),
                    Some(scope),
                    album_title,
                    album_artist,
                    total_tracks,
                );
                batch_jobs.push(id);
                touched_jobs.push(id);
            }
            GroupedEntry::Standalone(request) => {
                let id = self.insert_single_job(
                    request.link,
                    settings,
                    batch,
                    reason,
                    quality_override,
                    request.search_origin,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                batch_jobs.push(id);
                touched_jobs.push(id);
            }
        }
    }

    fn merge_scope_into_job(
        &mut self,
        target_id: u64,
        incoming: ReleaseAddition,
        new_batch: u64,
        reason: &str,
    ) -> (bool, Option<u64>) {
        let result = {
            let Some(job) = self.jobs.get_mut(&target_id) else {
                return (false, None);
            };
            apply_release_metadata(job, &incoming);
            let Some(needed) = filter_needed_scope(job, incoming.scope) else {
                update_release_subtitle(job);
                return self.finish_scope_merge(target_id, (false, None));
            };
            if job.plan.is_none() {
                let out = match job.phase {
                    Phase::Waiting => (false, None),
                    Phase::Planning | Phase::Active => {
                        union_pending(&mut job.pending_additions, needed);
                        (false, None)
                    }
                    Phase::Finished | Phase::Held | Phase::Eligible => {
                        let old_batch = reset_job_for_scope(job, new_batch, reason);
                        (true, old_batch)
                    }
                };
                update_release_subtitle(job);
                out
            } else {
                union_pending(&mut job.pending_additions, needed);
                match job.phase {
                    Phase::Waiting | Phase::Planning | Phase::Active => (false, None),
                    Phase::Held | Phase::Eligible | Phase::Finished => {
                        let old_batch = reset_job_for_scope(job, new_batch, reason);
                        (true, old_batch)
                    }
                }
            }
        };
        if let (true, old_batch) = result {
            detach_from_batch(&mut self.batches, old_batch, target_id);
        }
        self.finish_scope_merge(target_id, result)
    }

    fn finish_scope_merge(
        &mut self,
        target_id: u64,
        outcome: (bool, Option<u64>),
    ) -> (bool, Option<u64>) {
        self.sync_job_indexes(target_id);
        outcome
    }
}
