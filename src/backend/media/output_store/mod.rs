mod db;
mod paths;

pub(super) use paths::safe_directory;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rusqlite::Connection;
use tokio_util::sync::CancellationToken;

use super::{MediaError, blocking};
use paths::{STAGE_PREFIX, normalize_portable_root};

pub const RECEIPT_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS media_receipts (
    location TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    identity TEXT NOT NULL,
    variant TEXT NOT NULL,
    sha256 TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS media_stages (location TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS media_pending_updates (
    location TEXT PRIMARY KEY,
    old_sha256 TEXT NOT NULL,
    new_sha256 TEXT NOT NULL,
    path_location TEXT NOT NULL DEFAULT '',
    audio_identity TEXT,
    audio_variant TEXT
);
"#;

#[derive(Clone)]
pub(super) struct OutputStore {
    target: Arc<Mutex<OutputStoreTarget>>,
    db: Arc<Mutex<Option<Connection>>>,
}

struct OutputStoreTarget {
    database: PathBuf,
    portable_root: PathBuf,
    journal_policy: crate::storage::JournalPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    pub kind: &'static str,
    pub identity: String,
    pub variant: String,
}

#[derive(Clone)]
pub struct AudioReplacement {
    pub token: String,
    path: PathBuf,
    canonical: PathBuf,
    track: String,
    variant: String,
    digest: String,
}

pub fn migrate_replacement_receipts(db: &Connection) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('media_pending_updates') WHERE name='audio_identity')",
        [],
        |row| row.get(0),
    )?;
    if !present {
        db.execute_batch(
            "ALTER TABLE media_pending_updates ADD COLUMN audio_identity TEXT;
             ALTER TABLE media_pending_updates ADD COLUMN audio_variant TEXT;",
        )?;
    }
    Ok(())
}

pub(super) struct Stage {
    file: tempfile::TempPath,
    location: String,
}

impl Stage {
    pub fn path(&self) -> &Path {
        &self.file
    }
}

impl OutputStore {
    pub fn new(database: PathBuf, portable_root: PathBuf) -> Self {
        let portable_root = normalize_portable_root(portable_root);
        let journal_policy = crate::storage::JournalPolicy::for_path(&database);
        Self {
            target: Arc::new(Mutex::new(OutputStoreTarget {
                database,
                portable_root,
                journal_policy,
            })),
            db: Arc::new(Mutex::new(None)),
        }
    }

    pub fn retarget(
        &self,
        database: PathBuf,
        portable_root: PathBuf,
        journal_policy: crate::storage::JournalPolicy,
    ) {
        let portable_root = normalize_portable_root(portable_root);
        {
            let mut target = self
                .target
                .lock()
                .expect("output store target lock poisoned");
            target.database = database;
            target.portable_root = portable_root;
            target.journal_policy = journal_policy;
        }
        let mut slot = self.db.lock().expect("output store db lock poisoned");
        *slot = None;
    }

    pub async fn stage(&self, directory: &Path, suffix: &str) -> Result<Stage, MediaError> {
        let store = self.clone();
        let directory = directory.to_owned();
        let suffix = suffix.to_owned();
        blocking(move || {
            let file = tempfile::Builder::new()
                .prefix(STAGE_PREFIX)
                .suffix(&suffix)
                .tempfile_in(&directory)
                .map_err(|error| MediaError::disk(error).at_path(&directory))?
                .into_temp_path();
            let location = store.location(&file);
            store.with_db(|connection| {
                connection
                    .prepare_cached("INSERT INTO media_stages(location) VALUES (?1)")
                    .map_err(|_| db::storage_error())?
                    .execute([&location])
                    .map_err(|_| db::storage_error())
            })?;
            Ok(Stage { file, location })
        })
        .await
    }

    pub async fn discard(&self, stage: Stage) {
        let store = self.clone();
        let _ = blocking(move || {
            if stage.file.close().is_ok() {
                store.with_db(|connection| {
                    connection
                        .prepare_cached("DELETE FROM media_stages WHERE location = ?1")
                        .map_err(|_| db::storage_error())?
                        .execute([&stage.location])
                        .map_err(|_| db::storage_error())
                })?;
            }
            Ok(())
        })
        .await;
    }

    pub async fn cleanup_stages(&self) -> Result<(), MediaError> {
        let store = self.clone();
        blocking(move || store.cleanup_stages_sync()).await
    }

    pub async fn verify_variant(
        &self,
        path: &Path,
        receipt: &Receipt,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, MediaError> {
        let store = self.clone();
        let path = path.to_owned();
        let receipt = receipt.clone();
        let cancel = cancel.clone();
        blocking(move || {
            Ok(store
                .reuse_any(
                    &store.receipt_location(&path),
                    &path,
                    receipt.kind,
                    &receipt.identity,
                    &[&receipt.variant],
                    &cancel,
                )?
                .map(|(variant, _)| variant))
        })
        .await
    }

    pub async fn verify_any_variant(
        &self,
        path: &Path,
        kind: &'static str,
        identity: &str,
        accepted_variants: &[&'static str],
        cancel: &CancellationToken,
    ) -> Result<Option<String>, MediaError> {
        let store = self.clone();
        let path = path.to_owned();
        let identity = identity.to_owned();
        let accepted = accepted_variants.to_vec();
        let cancel = cancel.clone();
        blocking(move || {
            Ok(store
                .reuse_any(
                    &store.receipt_location(&path),
                    &path,
                    kind,
                    &identity,
                    &accepted,
                    &cancel,
                )?
                .map(|(variant, _)| variant))
        })
        .await
    }

    pub async fn verify(
        &self,
        path: &Path,
        receipt: &Receipt,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        Ok(self.verify_variant(path, receipt, cancel).await?.is_some())
    }

    pub async fn publish(
        &self,
        stage: Stage,
        path: &Path,
        receipt: &Receipt,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let (store, path, receipt, cancel) = (
            self.clone(),
            path.to_owned(),
            receipt.clone(),
            cancel.clone(),
        );
        blocking(move || store.publish_sync(stage, &path, &receipt, false, None, &cancel)).await
    }

    pub async fn publish_playlist(
        &self,
        stage: Stage,
        path: &Path,
        receipt: &Receipt,
        allow_refresh: bool,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let (store, path, receipt, cancel) = (
            self.clone(),
            path.to_owned(),
            receipt.clone(),
            cancel.clone(),
        );
        blocking(move || store.publish_sync(stage, &path, &receipt, allow_refresh, None, &cancel))
            .await
    }

    pub async fn offer_replacement(
        &self,
        path: &Path,
        track: &str,
        cancel: &CancellationToken,
    ) -> Result<AudioReplacement, MediaError> {
        let (store, path, track, cancel) = (
            self.clone(),
            path.to_owned(),
            track.to_owned(),
            cancel.clone(),
        );
        blocking(move || store.replacement(&path, &track, &cancel)).await
    }

    pub async fn verify_replacement(
        &self,
        path: &Path,
        track: &str,
        approval: &AudioReplacement,
        cancel: &CancellationToken,
    ) -> Result<(), MediaError> {
        let (store, path, track, approval, cancel) = (
            self.clone(),
            path.to_owned(),
            track.to_owned(),
            approval.clone(),
            cancel.clone(),
        );
        blocking(move || store.check_replacement(&path, &track, &approval, &cancel)).await
    }

    pub async fn verified_audio(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let (store, path, cancel) = (self.clone(), path.to_owned(), cancel.clone());
        blocking(move || store.verified_audio_sync(&path, &cancel)).await
    }

    pub async fn publish_replacement(
        &self,
        stage: Stage,
        path: &Path,
        receipt: &Receipt,
        approval: &AudioReplacement,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let (store, path, receipt, approval, cancel) = (
            self.clone(),
            path.to_owned(),
            receipt.clone(),
            approval.clone(),
            cancel.clone(),
        );
        blocking(move || store.publish_sync(stage, &path, &receipt, true, Some(&approval), &cancel))
            .await
    }
}

pub(super) trait CheckCancelled {
    fn check(&self) -> Result<(), MediaError>;
}

impl CheckCancelled for CancellationToken {
    fn check(&self) -> Result<(), MediaError> {
        if self.is_cancelled() {
            Err(MediaError::cancelled())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
use {db::storage_error, paths::file_hash, rusqlite::params, std::fs};

#[cfg(test)]
mod tests;
