//! Credential-free recovery data, scoped only to a verified account fingerprint.
use super::{Batch, FileDto, JobDto, Phase, Queue, Status, releases::ReleaseScope};
use crate::{
    app::App,
    error::{AppError, Result},
    media::ReleaseLayout,
    qobuz::normalize_link,
    storage::Settings,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS queue_checkpoints (fingerprint TEXT PRIMARY KEY, value TEXT NOT NULL);";

#[derive(Serialize, Deserialize)]
struct SavedJob {
    dto: JobDto,
    settings: Settings,
    scope: Option<ReleaseScope>,
    release_id: Option<String>,
    pinned: BTreeMap<String, ReleaseLayout>,
    tracks: BTreeMap<String, FileDto>,
    track_order: Vec<String>,
    playlist: Option<super::playlists::PlaylistMember>,
    paths: BTreeMap<usize, std::path::PathBuf>,
    row_order: (u64, usize),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Checkpoint {
    paused: bool,
    jobs: Vec<SavedJob>,
    playlists: BTreeMap<u64, super::playlists::PlaylistGroup>,
}

impl Queue {
    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            paused: self.user_paused,
            playlists: self.playlists.clone(),
            jobs: self
                .ordered_jobs()
                .into_iter()
                .map(|job| {
                    let mut dto = job.dto.clone();
                    dto.thumbnail = None;
                    dto.url = format!(
                        "https://play.qobuz.com/{}/{}",
                        job.link.key.kind.as_str(),
                        job.link.key.id
                    );
                    if dto.title == job.link.original_url {
                        dto.title.clone_from(&dto.url);
                    }
                    for file in &mut dto.files {
                        file.replacement_token = None;
                    }
                    let tracks = job
                        .plan
                        .as_ref()
                        .map(|plan| {
                            plan.tracks
                                .iter()
                                .enumerate()
                                .filter_map(|(index, track)| {
                                    dto.files
                                        .iter()
                                        .find(|file| file.id == job.audio_file_id(index))
                                        .map(|file| (track.id.clone(), file.clone()))
                                })
                                .collect()
                        })
                        .unwrap_or_else(|| job.restored_files.clone());
                    SavedJob {
                        dto,
                        settings: job.settings.clone(),
                        scope: job.release_scope.clone(),
                        release_id: job.release_id.clone(),
                        pinned: job.pinned.clone(),
                        tracks,
                        track_order: job
                            .plan
                            .as_ref()
                            .map(|plan| plan.tracks.iter().map(|track| track.id.clone()).collect())
                            .unwrap_or_else(|| job.restored_order.clone()),
                        playlist: job.playlist.clone(),
                        paths: job.paths.clone(),
                        row_order: job.row_order,
                    }
                })
                .collect(),
        }
    }

    fn restore(&mut self, saved: Checkpoint) {
        if !self.jobs.is_empty() {
            return;
        }
        self.user_paused = saved.paused;
        self.playlists = saved.playlists;
        for saved in saved.jobs {
            let Ok(link) = normalize_link(&saved.dto.url) else {
                continue;
            };
            let id = saved.dto.id;
            if id == 0 || self.jobs.contains_key(&id) {
                continue;
            }
            let high_water = self.next_id;
            self.next_id = id.saturating_sub(1);
            self.next_batch += 1;
            let batch = self.next_batch;
            let created = self.insert_single_job(
                link,
                &saved.settings,
                batch,
                "Restoring the saved queue.",
                None,
                false,
                saved.release_id.is_some(),
                saved.release_id,
                saved.scope,
                None,
                None,
                None,
            );
            self.next_id = self.next_id.max(high_water);
            let job = self.jobs.get_mut(&created).expect("inserted recovery job");
            job.dto = saved.dto;
            job.dto.id = created;
            job.generation = job.dto.generation.saturating_add(1);
            job.pinned = saved.pinned;
            job.playlist = saved.playlist;
            job.paths = saved.paths;
            job.row_order = saved.row_order;
            job.restored_files = saved.tracks;
            job.restored_order = saved.track_order;
            job.phase = if matches!(
                job.dto.status,
                Status::Completed
                    | Status::Cancelled
                    | Status::Failed
                    | Status::Unavailable
                    | Status::Incomplete
            ) {
                Phase::Finished
            } else {
                Phase::Waiting
            };
            self.batches.insert(
                batch,
                Batch {
                    jobs: vec![created],
                    confirmation: None,
                    planning: false,
                },
            );
        }
        self.changed();
    }
}

impl App {
    /// One structural checkpoint per boundary. Progress callbacks never write SQLite.
    pub(crate) async fn checkpoint_queue(self: &std::sync::Arc<Self>) {
        {
            let state = self.state();
            if state.queue_restore_pending
                || !state.queue.journal_dirty
                || state.ensure_ready().is_err()
            {
                return;
            }
        }
        let _operation = self.queue_journal_operations.lock().await;
        let app = self.clone();
        let result = tokio::task::spawn_blocking(move || app.checkpoint_queue_blocking()).await;
        if !matches!(result, Ok(Ok(()))) {
            eprintln!("Queue recovery checkpoint could not be saved: {result:?}");
        }
    }

    fn checkpoint_queue_blocking(&self) -> Result<()> {
        let captured = {
            let mut state = self.state();
            if state.queue_restore_pending
                || !state.queue.journal_dirty
                || state.ensure_ready().is_err()
            {
                return Ok(());
            }
            let Some(fingerprint) = state.fingerprint.clone() else {
                return Ok(());
            };
            let checkpoint = state.queue.checkpoint();
            state.queue_journal_scopes.insert(fingerprint.clone());
            state.queue.journal_dirty = false;
            (fingerprint, checkpoint)
        };
        let value = serde_json::to_string(&captured.1).map_err(|_| {
            AppError::invalid("queue", "The queue checkpoint could not be encoded.")
        })?;
        let result = self.storage.with_db(|db| {
            let tx = db.transaction().map_err(AppError::database)?;
            tx.prepare_cached(
                "INSERT OR REPLACE INTO queue_checkpoints(fingerprint,value) VALUES (?1,?2)",
            )
            .map_err(AppError::database)?
            .execute(params![captured.0, value])
            .map_err(AppError::database)?;
            tx.commit().map_err(AppError::database)
        });
        if result.is_err() {
            self.state().queue.journal_dirty = true;
        }
        result
    }

    pub(crate) async fn clear_queue_checkpoint(&self, fingerprint: Option<String>) {
        let _operation = self.queue_journal_operations.lock().await;
        let mut scopes = std::mem::take(&mut self.state().queue_journal_scopes);
        scopes.extend(fingerprint);
        if !scopes.is_empty() {
            let storage = self.storage.clone();
            let _ = tokio::task::spawn_blocking(move || {
                storage.with_db(|db| {
                    let tx = db.transaction().map_err(AppError::database)?;
                    for fingerprint in scopes {
                        tx.prepare_cached("DELETE FROM queue_checkpoints WHERE fingerprint=?1")
                            .map_err(AppError::database)?
                            .execute([fingerprint])
                            .map_err(AppError::database)?;
                    }
                    tx.commit().map_err(AppError::database)
                })
            })
            .await;
        }
    }

    pub(crate) async fn restore_queue(
        self: &std::sync::Arc<Self>,
        epoch: u64,
        fingerprint: String,
        revision: u64,
    ) {
        let _operation = self.queue_journal_operations.lock().await;
        let app = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let value: Result<Option<String>> = app.storage.with_db(|db| {
                db.prepare_cached("SELECT value FROM queue_checkpoints WHERE fingerprint=?1")
                    .map_err(AppError::database)?
                    .query_row([&fingerprint], |row| row.get(0))
                    .optional()
                    .map_err(AppError::database)
            });
            let saved = value
                .ok()
                .flatten()
                .and_then(|value| serde_json::from_str::<Checkpoint>(&value).ok());
            let mut state = app.state();
            if state.account_epoch == epoch {
                state.queue_restore_pending = false;
            }
            if state.queue.revision == revision
                && state.account_epoch == epoch
                && state.fingerprint.as_ref() == Some(&fingerprint)
                && !state.closing
                && let Some(saved) = saved
            {
                let highest = saved
                    .jobs
                    .iter()
                    .flat_map(|job| job.dto.files.iter())
                    .map(|file| file.attempt)
                    .max()
                    .unwrap_or(0);
                app.media.advance_transfer_attempt(highest);
                state.queue.restore(saved);
            }
        })
        .await;
        self.wake_scheduler();
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
