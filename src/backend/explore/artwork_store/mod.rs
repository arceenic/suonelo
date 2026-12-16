mod prune;
mod queries;

use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use super::cache::now_secs;
use crate::{
    error::{AppError, Result},
    media::explore_artwork::{Ladder, RECIPE, VariantSet},
    storage::Storage,
};
use prune::{LEASE_SECS, prune};
pub(in crate::explore) use queries::{lease, load, read_jpeg, reusable};

pub(super) const MAX_ENCODED_BYTES: i64 = 48 * 1024 * 1024;
pub(super) const MAX_VARIANT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct StoredVariant {
    pub width: u32,
    pub height: u32,
    pub encoded_bytes: usize,
}

#[derive(Clone, Debug)]
pub(super) struct StoredSet {
    pub revision: String,
    pub variants: Vec<StoredVariant>,
}

pub(super) fn source_hash(url: &str, ladder: Ladder) -> String {
    let mut digest = Sha256::new();
    digest.update(ladder.key().as_bytes());
    digest.update(url.as_bytes());
    hex::encode(digest.finalize())
}

pub(super) fn migrate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS explore_artwork_sets (
        account_fp TEXT NOT NULL, source_hash TEXT NOT NULL, revision TEXT NOT NULL,
        recipe INTEGER NOT NULL, request_id INTEGER NOT NULL, fetched_at INTEGER NOT NULL,
        touched_at INTEGER NOT NULL, pinned INTEGER NOT NULL DEFAULT 0,
        previous_revision TEXT, variant_count INTEGER NOT NULL, lease_until INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(account_fp,source_hash));
        CREATE TABLE IF NOT EXISTS explore_artwork_variants (
        account_fp TEXT NOT NULL, source_hash TEXT NOT NULL, revision TEXT NOT NULL,
        recipe INTEGER NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL,
        jpeg BLOB NOT NULL, byte_len INTEGER NOT NULL, fetched_at INTEGER NOT NULL,
        PRIMARY KEY(account_fp,source_hash,revision,recipe,width));
        CREATE TABLE IF NOT EXISTS explore_artwork_membership (
        account_fp TEXT NOT NULL, item_key TEXT NOT NULL, role TEXT NOT NULL,
        source_hash TEXT NOT NULL, PRIMARY KEY(account_fp,item_key,role));
        CREATE TABLE IF NOT EXISTS explore_artwork_pins (
        account_fp TEXT NOT NULL, category TEXT NOT NULL, source_hash TEXT NOT NULL,
        PRIMARY KEY(account_fp,category,source_hash));
        CREATE TABLE IF NOT EXISTS explore_artwork_clock (id INTEGER PRIMARY KEY CHECK(id=1),value INTEGER NOT NULL);
        INSERT OR IGNORE INTO explore_artwork_clock VALUES (1,0);",
    )?;
    ensure_indexes(db)
}

pub(crate) fn ensure_indexes(db: &Connection) -> rusqlite::Result<()> {
    let present: i64 = db
        .prepare_cached(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index'
             AND name IN ('idx_explore_artwork_membership_source', 'idx_explore_artwork_pins_source')",
        )?
        .query_row([], |r| r.get(0))?;
    if present >= 2 {
        return Ok(());
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_explore_artwork_membership_source
            ON explore_artwork_membership (account_fp, source_hash);
        CREATE INDEX IF NOT EXISTS idx_explore_artwork_pins_source
            ON explore_artwork_pins (account_fp, source_hash);",
    )
}

pub(super) fn next_ticket(storage: &Storage) -> Result<i64> {
    storage.with_db(|db| {
        db.prepare_cached(
            "UPDATE explore_artwork_clock SET value=value+1 WHERE id=1 RETURNING value",
        )
        .map_err(AppError::database)?
        .query_row([], |row| row.get(0))
        .map_err(AppError::database)
    })
}

pub(super) fn record_membership(
    db: &Connection,
    account: &str,
    item_key: &str,
    role: &str,
    source: &str,
) -> rusqlite::Result<()> {
    db.prepare_cached(
        "INSERT INTO explore_artwork_membership VALUES (?1,?2,?3,?4)
         ON CONFLICT(account_fp,item_key,role) DO UPDATE SET source_hash=excluded.source_hash
         WHERE explore_artwork_membership.source_hash<>excluded.source_hash",
    )?
    .execute(params![account, item_key, role, source])?;
    Ok(())
}

pub(super) struct Publication<'a> {
    pub account: &'a str,
    pub source: &'a str,
    pub request_id: i64,
    pub set: &'a VariantSet,
    pub legacy_hashes: &'a [String],
    pub foreground: bool,
}

/// Final admission is the linearization point. Busy acquisition and all writes precede it.
/// An admitted transaction can settle after cancellation, only inside its captured namespace.
pub(super) fn publish(
    storage: &Storage,
    publication: Publication<'_>,
    admit: impl FnOnce() -> bool,
) -> Result<bool> {
    let Publication {
        account,
        source,
        request_id,
        set,
        legacy_hashes,
        foreground,
    } = publication;
    storage.with_db(|db| {
        let tx = db.transaction().map_err(AppError::database)?;
        let newer: bool = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM explore_artwork_sets
                 WHERE account_fp=?1 AND source_hash=?2 AND request_id>?3)",
            )
            .map_err(AppError::database)?
            .query_row(params![account, source, request_id], |r| r.get(0))
            .map_err(AppError::database)?;
        if newer {
            return Ok(false);
        }
        let now = now_secs();
        insert_variants(&tx, account, source, set, now).map_err(AppError::database)?;
        tx.prepare_cached(
            "INSERT INTO explore_artwork_sets
             (account_fp,source_hash,revision,recipe,request_id,fetched_at,touched_at,pinned,previous_revision,variant_count,lease_until)
             VALUES (?1,?2,?3,?4,?5,?6,?6,0,NULL,?7,?8)
             ON CONFLICT(account_fp,source_hash) DO UPDATE SET revision=excluded.revision,
             previous_revision=CASE WHEN explore_artwork_sets.revision<>excluded.revision THEN explore_artwork_sets.revision ELSE explore_artwork_sets.previous_revision END,
             variant_count=excluded.variant_count,
             lease_until=MAX(explore_artwork_sets.lease_until,excluded.lease_until),
             recipe=excluded.recipe,request_id=excluded.request_id,fetched_at=excluded.fetched_at,touched_at=excluded.touched_at",
        )
        .map_err(AppError::database)?
        .execute(params![
            account,
            source,
            set.revision,
            RECIPE,
            request_id,
            now,
            set.variants.len() as i64,
            if foreground { now + LEASE_SECS } else { 0 }
        ])
        .map_err(AppError::database)?;
        prune(&tx, account, source).map_err(AppError::database)?;
        let retained: bool = tx
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM explore_artwork_sets WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4)",
            )
            .map_err(AppError::database)?
            .query_row(params![account, source, set.revision, RECIPE], |row| row.get(0))
            .map_err(AppError::database)?;
        if !retained {
            return Ok(false);
        }
        if !legacy_hashes.is_empty() {
            let mut del_legacy = tx
                .prepare_cached("DELETE FROM explore_artwork_cache WHERE url_hash=?1")
                .map_err(AppError::database)?;
            for hash in legacy_hashes {
                del_legacy.execute([hash]).map_err(AppError::database)?;
            }
        }
        if !admit() {
            return Ok(false);
        }
        // No AppState or lifecycle lock is held across commit / filesystem synchronization.
        tx.commit().map_err(AppError::database)?;
        Ok(true)
    })
}

fn insert_variants(
    db: &Connection,
    account: &str,
    source: &str,
    set: &VariantSet,
    now: i64,
) -> rusqlite::Result<()> {
    let mut stmt = db.prepare_cached(
        "INSERT OR REPLACE INTO explore_artwork_variants
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    for variant in &set.variants {
        stmt.execute(params![
            account,
            source,
            set.revision,
            RECIPE,
            variant.width,
            variant.height,
            variant.jpeg,
            variant.jpeg.len() as i64,
            now
        ])?;
    }
    Ok(())
}
