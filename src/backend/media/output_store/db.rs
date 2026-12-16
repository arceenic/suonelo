use std::{fs, io, path::Path, time::Duration};

use rusqlite::{Connection, OptionalExtension, params};
use tokio_util::sync::CancellationToken;

use super::super::{MediaError, is_reparse_or_symlink};
use super::paths::{encode_location, file_hash, scoped_path, stage_path};
use super::{AudioReplacement, CheckCancelled, OutputStore, Receipt, Stage};

pub(super) fn storage_error() -> MediaError {
    MediaError::new(
        "file_index",
        "The finalized-file index could not be accessed.",
        true,
    )
}

pub(super) fn conflict(path: &Path) -> MediaError {
    MediaError::new(
        "output_conflict",
        "The path already contains a file that could not be verified for this output.",
        false,
    )
    .at_path(path)
}

fn check_regular_file(path: &Path) -> Result<bool, MediaError> {
    match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() && !is_reparse_or_symlink(&info) => Ok(true),
        Ok(_) => Err(conflict(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(MediaError::disk(error)),
    }
}

fn same_variant(stored: &str, expected: &str, kind: &str) -> bool {
    if stored == expected {
        return true;
    }
    if !matches!(kind, "audio" | "audio_preview") {
        return false;
    }
    let parse = |text: &str| {
        let mut value = serde_json::from_str::<serde_json::Value>(text).ok()?;
        let fields = value.as_object_mut()?;
        fields.remove("_lyrics");
        fields.remove("reencode_flac");
        Some(value)
    };
    match (parse(stored), parse(expected)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

impl OutputStore {
    pub(super) fn with_db<T>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T, MediaError>,
    ) -> Result<T, MediaError> {
        let mut slot = self.db.lock().expect("output store db lock poisoned");
        if slot.is_none() {
            let (database, journal_policy) = {
                let target = self
                    .target
                    .lock()
                    .expect("output store target lock poisoned");
                (target.database.clone(), target.journal_policy)
            };
            let connection = Connection::open(&database).map_err(|_| storage_error())?;
            connection
                .busy_timeout(Duration::from_secs(5))
                .map_err(|_| storage_error())?;
            let _ = crate::storage::apply_journal_policy(&connection, journal_policy);
            *slot = Some(connection);
        }
        operation(slot.as_mut().expect("opened SQLite connection"))
    }

    pub(super) fn location(&self, path: &Path) -> String {
        let target = self
            .target
            .lock()
            .expect("output store target lock poisoned");
        encode_location(&target.portable_root, path)
    }

    pub(super) fn receipt_location(&self, path: &Path) -> String {
        crate::platform::paths::case_folded_text(&self.location(path))
    }

    fn portable_root(&self) -> std::path::PathBuf {
        self.target
            .lock()
            .expect("output store target lock poisoned")
            .portable_root
            .clone()
    }

    pub(super) fn cleanup_stages_sync(&self) -> Result<(), MediaError> {
        let root = self.portable_root();
        let (locations, updates) = self.with_db(|connection| {
            let mut stage_stmt = connection
                .prepare_cached("SELECT location FROM media_stages")
                .map_err(|_| storage_error())?;
            let locations = stage_stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|_| storage_error())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| storage_error())?;

            let mut update_stmt = connection
                .prepare_cached("SELECT location, path_location FROM media_pending_updates")
                .map_err(|_| storage_error())?;
            let updates = update_stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|_| storage_error())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| storage_error())?;
            Ok((locations, updates))
        })?;

        let mut removed = Vec::new();
        for location in locations {
            if let Some(path) = stage_path(&root, &location)
                && let Err(error) = fs::remove_file(path)
                && error.kind() != io::ErrorKind::NotFound
            {
                continue;
            }
            removed.push(location);
        }
        if !removed.is_empty() {
            self.with_db(|connection| {
                let transaction = connection.transaction().map_err(|_| storage_error())?;
                {
                    let mut stmt = transaction
                        .prepare_cached("DELETE FROM media_stages WHERE location = ?1")
                        .map_err(|_| storage_error())?;
                    for location in &removed {
                        stmt.execute([location]).map_err(|_| storage_error())?;
                    }
                }
                transaction.commit().map_err(|_| storage_error())
            })?;
        }

        let cancel = CancellationToken::new();
        for (location, raw_location) in updates {
            let source = if raw_location.is_empty() {
                &location
            } else {
                &raw_location
            };
            if let Some(path) = scoped_path(&root, source) {
                self.reconcile_update(&location, &path, &cancel)?;
            }
        }
        Ok(())
    }

    pub(super) fn reuse_any<S: AsRef<str>>(
        &self,
        key: &str,
        path: &Path,
        kind: &str,
        identity: &str,
        accepted_variants: &[S],
        cancel: &CancellationToken,
    ) -> Result<Option<(String, String)>, MediaError> {
        self.reconcile_update(key, path, cancel)?;
        if !check_regular_file(path)? {
            return Ok(None);
        }
        let stored: Option<(String, String)> = self.with_db(|connection| {
            connection
                .prepare_cached(
                    "SELECT variant, sha256 FROM media_receipts WHERE location = ?1 AND kind = ?2 AND identity = ?3",
                )
                .map_err(|_| storage_error())?
                .query_row(params![key, kind, identity], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
                .map_err(|_| storage_error())
        })?;
        let Some((variant, expected)) = stored else {
            return Err(conflict(path));
        };
        if !accepted_variants
            .iter()
            .any(|expected_variant| same_variant(&variant, expected_variant.as_ref(), kind))
        {
            return Err(conflict(path));
        }
        if expected != file_hash(path, Some(cancel))? {
            return Err(conflict(path));
        }
        Ok(Some((variant, expected)))
    }

    pub(super) fn reconcile_update(
        &self,
        key: &str,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), MediaError> {
        let pending: Option<(String, String, Option<String>, Option<String>)> =
            self.with_db(|connection| {
                connection
                    .prepare_cached(
                        "SELECT old_sha256, new_sha256, audio_identity, audio_variant FROM media_pending_updates WHERE location = ?1",
                    )
                    .map_err(|_| storage_error())?
                    .query_row([key], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })
                    .optional()
                    .map_err(|_| storage_error())
            })?;
        let Some((old, new, audio_identity, audio_variant)) = pending else {
            return Ok(());
        };
        let digest = if check_regular_file(path)? {
            Some(file_hash(path, Some(cancel))?)
        } else {
            None
        };
        let matched = digest.as_deref() == Some(new.as_str());
        self.finish_pending_update_row(
            key,
            &old,
            &new,
            matched,
            audio_identity.as_deref().zip(audio_variant.as_deref()),
        )
    }

    fn finish_pending_update_row(
        &self,
        key: &str,
        old: &str,
        new: &str,
        matched: bool,
        audio: Option<(&str, &str)>,
    ) -> Result<(), MediaError> {
        self.with_db(|connection| {
            let transaction = connection.transaction().map_err(|_| storage_error())?;
            if matched {
                if let Some((identity, variant)) = audio {
                    transaction
                        .prepare_cached(
                            "UPDATE media_receipts SET sha256=?1, variant=?2 WHERE location=?3 AND kind='audio' AND identity=?4 AND sha256=?5",
                        )
                        .map_err(|_| storage_error())?
                        .execute(params![new, variant, key, identity, old])
                        .map_err(|_| storage_error())?;
                } else {
                    transaction
                        .prepare_cached(
                            "UPDATE media_receipts SET sha256 = ?1 WHERE location = ?2 AND kind = 'playlist' AND sha256 = ?3",
                        )
                        .map_err(|_| storage_error())?
                        .execute(params![new, key, old])
                        .map_err(|_| storage_error())?;
                }
            }
            transaction
                .prepare_cached("DELETE FROM media_pending_updates WHERE location = ?1")
                .map_err(|_| storage_error())?
                .execute([key])
                .map_err(|_| storage_error())?;
            transaction.commit().map_err(|_| storage_error())
        })
    }

    pub(super) fn replacement(
        &self,
        path: &Path,
        track: &str,
        cancel: &CancellationToken,
    ) -> Result<AudioReplacement, MediaError> {
        let key = self.receipt_location(path);
        self.reconcile_update(&key, path, cancel)?;
        if !check_regular_file(path)? {
            return Err(conflict(path));
        }
        let canonical = dunce::canonicalize(path).map_err(|_| conflict(path))?;
        let (variant, digest): (String, String) = self
            .with_db(|db| {
                db.prepare_cached(
                    "SELECT variant, sha256 FROM media_receipts WHERE location=?1 AND kind='audio' AND identity=?2",
                )
                .map_err(|_| storage_error())?
                .query_row(params![key, track], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()
                .map_err(|_| storage_error())
            })?
            .ok_or_else(|| conflict(path))?;
        if file_hash(path, Some(cancel))? != digest {
            return Err(conflict(path));
        }
        Ok(AudioReplacement {
            token: format!("{:032x}", rand::random::<u128>()),
            path: path.to_owned(),
            canonical,
            track: track.to_owned(),
            variant,
            digest,
        })
    }

    pub(super) fn check_replacement(
        &self,
        path: &Path,
        track: &str,
        approval: &AudioReplacement,
        cancel: &CancellationToken,
    ) -> Result<(), MediaError> {
        if approval.path != path || approval.track != track {
            return Err(conflict(path));
        }
        let current = self.replacement(path, track, cancel)?;
        if current.canonical != approval.canonical
            || current.variant != approval.variant
            || current.digest != approval.digest
        {
            return Err(conflict(path));
        }
        Ok(())
    }

    pub(super) fn verified_audio_sync(
        &self,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        if !fs::symlink_metadata(path)
            .is_ok_and(|info| info.is_file() && !is_reparse_or_symlink(&info))
        {
            return Ok(false);
        }
        let expected: Option<String> = self.with_db(|connection| {
            connection
                .prepare_cached(
                    "SELECT sha256 FROM media_receipts WHERE location = ?1 AND kind IN ('audio', 'audio_preview')",
                )
                .map_err(|_| storage_error())?
                .query_row([self.receipt_location(path)], |row| row.get(0))
                .optional()
                .map_err(|_| storage_error())
        })?;
        let Some(expected) = expected else {
            return Ok(false);
        };
        match file_hash(path, Some(cancel)) {
            Ok(actual) => Ok(expected == actual),
            Err(error) if error.code == "disk" => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn publish_sync(
        &self,
        stage: Stage,
        path: &Path,
        receipt: &Receipt,
        allow_refresh: bool,
        replacement: Option<&AudioReplacement>,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let mut file = Some(stage.file);
        let result =
            self.publish_inner(&mut file, path, receipt, allow_refresh, replacement, cancel);
        if file.is_none_or(|file| file.close().is_ok()) {
            let _ = self.with_db(|connection| {
                let _ = connection
                    .prepare_cached("DELETE FROM media_stages WHERE location = ?1")
                    .and_then(|mut s| s.execute([&stage.location]));
                Ok(())
            });
        }
        result.map_err(|error| error.at_path(path))
    }

    fn publish_inner(
        &self,
        file: &mut Option<tempfile::TempPath>,
        path: &Path,
        receipt: &Receipt,
        allow_refresh: bool,
        replacement: Option<&AudioReplacement>,
        cancel: &CancellationToken,
    ) -> Result<bool, MediaError> {
        let key = self.receipt_location(path);
        let existing_hash = if let Some(approval) = replacement {
            self.check_replacement(path, &receipt.identity, approval, cancel)?;
            Some(approval.digest.clone())
        } else {
            self.reuse_any(
                &key,
                path,
                receipt.kind,
                &receipt.identity,
                &[&receipt.variant],
                cancel,
            )?
            .map(|(_, sha)| sha)
        };
        if existing_hash.is_some() && !allow_refresh && receipt.kind != "playlist" {
            return Ok(true);
        }
        let stage_path = file.as_ref().expect("unpublished temporary path");
        let sha256 = file_hash(stage_path, Some(cancel))?;
        cancel.check()?;
        fs::OpenOptions::new()
            .write(true)
            .open(stage_path)
            .and_then(|file| file.sync_all())
            .map_err(MediaError::disk)?;
        if let Some(previous) = &existing_hash {
            if previous == &sha256 && replacement.is_none() {
                return Ok(true);
            }
            if !allow_refresh || replacement.is_some_and(|a| &a.digest != previous) {
                return Err(conflict(path));
            }
            self.record_pending_update(&key, path, previous, &sha256, receipt, replacement)?;
        } else {
            self.record_new_receipt(&key, receipt, &sha256)?;
        }
        self.persist_stage(
            file,
            path,
            &key,
            &sha256,
            existing_hash.as_deref(),
            receipt,
            replacement.is_some(),
        )?;
        Ok(false)
    }

    fn record_pending_update(
        &self,
        key: &str,
        path: &Path,
        previous: &str,
        sha256: &str,
        receipt: &Receipt,
        replacement: Option<&AudioReplacement>,
    ) -> Result<(), MediaError> {
        self.with_db(|connection| {
            let recorded: String = connection
                .prepare_cached("SELECT sha256 FROM media_receipts WHERE location = ?1")
                .map_err(|_| storage_error())?
                .query_row([key], |row| row.get(0))
                .map_err(|_| storage_error())?;
            if recorded != previous {
                return Err(conflict(path));
            }
            let audio = replacement.map(|_| (&receipt.identity, &receipt.variant));
            connection
                .prepare_cached(
                    "INSERT OR REPLACE INTO media_pending_updates(location, old_sha256, new_sha256, path_location, audio_identity, audio_variant) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(|_| storage_error())?
                .execute(params![
                    key,
                    previous,
                    sha256,
                    self.location(path),
                    audio.map(|(id, _)| id),
                    audio.map(|(_, variant)| variant),
                ])
                .map_err(|_| storage_error())?;
            Ok(())
        })
    }

    fn record_new_receipt(
        &self,
        key: &str,
        receipt: &Receipt,
        sha256: &str,
    ) -> Result<(), MediaError> {
        self.with_db(|connection| {
            connection
                .prepare_cached(
                    "INSERT OR REPLACE INTO media_receipts(location, kind, identity, variant, sha256) VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .map_err(|_| storage_error())?
                .execute(params![
                    key,
                    receipt.kind,
                    receipt.identity,
                    receipt.variant,
                    sha256
                ])
                .map_err(|_| storage_error())?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn persist_stage(
        &self,
        file: &mut Option<tempfile::TempPath>,
        path: &Path,
        key: &str,
        sha256: &str,
        previous: Option<&str>,
        receipt: &Receipt,
        has_replacement: bool,
    ) -> Result<(), MediaError> {
        let stage = file.take().expect("unpublished temporary path");
        let persisted = if previous.is_some() {
            stage.persist(path)
        } else {
            stage.persist_noclobber(path)
        };
        if let Err(error) = persisted {
            *file = Some(error.path);
            let _ = self.with_db(|connection| {
                if previous.is_some() {
                    let _ = connection
                        .prepare_cached("DELETE FROM media_pending_updates WHERE location = ?1")
                        .and_then(|mut s| s.execute([key]));
                } else {
                    let _ = connection
                        .prepare_cached(
                            "DELETE FROM media_receipts WHERE location = ?1 AND sha256 = ?2",
                        )
                        .and_then(|mut s| s.execute(params![key, sha256]));
                }
                Ok(())
            });
            return Err(if error.error.kind() == io::ErrorKind::AlreadyExists {
                conflict(path)
            } else {
                MediaError::disk(error.error).at_path(path)
            });
        }
        if let Some(previous) = previous {
            let audio =
                has_replacement.then_some((receipt.identity.as_str(), receipt.variant.as_str()));
            self.finish_pending_update_row(key, previous, sha256, true, audio)?;
        }
        Ok(())
    }
}
