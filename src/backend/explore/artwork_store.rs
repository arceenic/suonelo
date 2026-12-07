use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::cache::{EXPLORE_CACHE_TTL_SECS, now_secs};
use crate::{
    error::{AppError, Result},
    media::explore_artwork::{Ladder, RECIPE, Timings, Variant, VariantSet},
    storage::Storage,
};

pub(super) const MAX_ENCODED_BYTES: i64 = 48 * 1024 * 1024;
pub(super) const MAX_VARIANT_BYTES: usize = 8 * 1024 * 1024;
const MAX_LEASE_SETS: usize = 32;
const MAX_LEASE_BYTES: i64 = 16 * 1024 * 1024;
const LEASE_SECS: i64 = 60;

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
        previous_revision TEXT, variant_count INTEGER NOT NULL,lease_until INTEGER NOT NULL DEFAULT 0,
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
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_explore_artwork_membership_source
            ON explore_artwork_membership (account_fp, source_hash);
        CREATE INDEX IF NOT EXISTS idx_explore_artwork_pins_source
            ON explore_artwork_pins (account_fp, source_hash);",
    )
}

pub(super) fn next_ticket(storage: &Storage) -> Result<i64> {
    storage.with_db(|db| {
        db.query_row(
            "UPDATE explore_artwork_clock SET value=value+1 WHERE id=1 RETURNING value",
            [],
            |row| row.get(0),
        )
        .map_err(AppError::database)
    })
}

/// Public URL-derived content may be copied only after the receiving account's own
/// feed/role membership establishes the exact source. Donor URLs/namespaces never escape.
pub(super) fn reusable(storage: &Storage, account: &str, source: &str) -> Option<VariantSet> {
    storage.with_db(|db| {
        let donor:Option<(String,String,u32)>=db.prepare_cached("SELECT account_fp,revision,variant_count
            FROM explore_artwork_sets WHERE source_hash=?1 AND account_fp<>?2 AND recipe=?3
            AND fetched_at>?4 AND variant_count BETWEEN 1 AND 4
            AND EXISTS(SELECT 1 FROM explore_artwork_membership WHERE account_fp=?2 AND source_hash=?1)
            ORDER BY fetched_at DESC,request_id DESC LIMIT 1").map_err(AppError::database)?
            .query_row(params![source,account,RECIPE,now_secs()-EXPLORE_CACHE_TTL_SECS],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(AppError::database)?;
        let Some((donor,revision,count))=donor else {return Ok(None);};
        let mut stmt=db.prepare_cached("SELECT width,height,jpeg FROM explore_artwork_variants
            WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4 AND byte_len>0
            AND byte_len<=?5 AND length(jpeg)=byte_len ORDER BY width LIMIT 4").map_err(AppError::database)?;
        let variants=stmt.query_map(params![donor,source,revision,RECIPE,MAX_VARIANT_BYTES as i64],|r|Ok(Variant {width:r.get(0)?,height:r.get(1)?,jpeg:r.get(2)?}))
            .map_err(AppError::database)?.collect::<rusqlite::Result<Vec<_>>>().map_err(AppError::database)?;
        if variants.len()!=count as usize {return Ok(None);}
        Ok(Some(VariantSet {revision,variants,timings:Timings::default()}))
    }).ok().flatten()
}

pub(super) fn record_membership(
    db: &Connection,
    account: &str,
    item_key: &str,
    role: &str,
    source: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO explore_artwork_membership VALUES (?1,?2,?3,?4)
        ON CONFLICT(account_fp,item_key,role) DO UPDATE SET source_hash=excluded.source_hash
        WHERE explore_artwork_membership.source_hash<>excluded.source_hash",
        params![account, item_key, role, source],
    )?;
    Ok(())
}

pub(super) fn load(storage: &Storage, account: &str, source: &str) -> Option<StoredSet> {
    storage.with_db(|db| {
        let active: Option<(String,u32)> = db.prepare_cached("SELECT revision,variant_count FROM explore_artwork_sets
            WHERE account_fp=?1 AND source_hash=?2 AND recipe=?3 AND fetched_at>?4")
            .map_err(AppError::database)?.query_row(params![account, source, RECIPE,
                now_secs() - EXPLORE_CACHE_TTL_SECS], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(AppError::database)?;
        let Some((revision,count)) = active else { return Ok(None); };
        let mut stmt = db.prepare_cached("SELECT width,height,byte_len FROM explore_artwork_variants
            WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4 ORDER BY width")
            .map_err(AppError::database)?;
        let variants = stmt.query_map(params![account, source, revision, RECIPE], |r| {
            Ok(StoredVariant { width: r.get(0)?, height: r.get(1)?, encoded_bytes: r.get::<_,u32>(2)? as usize })
        }).map_err(AppError::database)?.collect::<rusqlite::Result<Vec<_>>>().map_err(AppError::database)?;
        if variants.is_empty() || variants.len() != count as usize { return Ok(None); }
        let now = now_secs();
        db.execute(
            "UPDATE explore_artwork_sets SET touched_at=?3
            WHERE account_fp=?1 AND source_hash=?2 AND touched_at<?4",
            params![account, source, now, now - 30],
        )
        .map_err(AppError::database)?;
        Ok(Some(StoredSet { revision, variants }))
    }).ok().flatten()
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
        let newer: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM explore_artwork_sets
            WHERE account_fp=?1 AND source_hash=?2 AND request_id>?3)",
            params![account, source, request_id], |r| r.get(0)).map_err(AppError::database)?;
        if newer { return Ok(false); }
        let now = now_secs();
        insert_variants(&tx, account, source, set, now).map_err(AppError::database)?;
        tx.execute("INSERT INTO explore_artwork_sets
            (account_fp,source_hash,revision,recipe,request_id,fetched_at,touched_at,pinned,previous_revision,variant_count,lease_until)
            VALUES (?1,?2,?3,?4,?5,?6,?6,0,NULL,?7,?8)
            ON CONFLICT(account_fp,source_hash) DO UPDATE SET revision=excluded.revision,
            previous_revision=CASE WHEN explore_artwork_sets.revision<>excluded.revision THEN explore_artwork_sets.revision ELSE explore_artwork_sets.previous_revision END,
            variant_count=excluded.variant_count,
            lease_until=MAX(explore_artwork_sets.lease_until,excluded.lease_until),
            recipe=excluded.recipe,request_id=excluded.request_id,fetched_at=excluded.fetched_at,touched_at=excluded.touched_at",
            params![account, source, set.revision, RECIPE, request_id, now, set.variants.len() as i64,if foreground {now+LEASE_SECS} else {0}]).map_err(AppError::database)?;
        prune(&tx, account,source).map_err(AppError::database)?;
        let retained:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM explore_artwork_sets WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4)",params![account,source,set.revision,RECIPE],|row|row.get(0)).map_err(AppError::database)?;
        if !retained {return Ok(false);}
        for hash in legacy_hashes {
            tx.execute("DELETE FROM explore_artwork_cache WHERE url_hash=?1", [hash]).map_err(AppError::database)?;
        }
        if !admit() { return Ok(false); }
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

pub(super) fn read_jpeg(
    storage: &Storage,
    account: &str,
    source: &str,
    revision: &str,
    width: u32,
) -> Option<Vec<u8>> {
    storage
        .with_db(|db| {
            db.prepare_cached(
                "SELECT v.jpeg FROM explore_artwork_variants v
            JOIN explore_artwork_sets s ON s.account_fp=v.account_fp AND s.source_hash=v.source_hash
                AND (s.revision=v.revision OR s.previous_revision=v.revision) AND s.recipe=v.recipe
            WHERE v.account_fp=?1 AND v.source_hash=?2 AND v.revision=?3 AND v.width=?4
                AND v.recipe=?5 AND v.byte_len>0 AND v.byte_len<=?6 AND length(v.jpeg)=v.byte_len
                AND EXISTS(SELECT 1 FROM explore_artwork_membership m
                    WHERE m.account_fp=v.account_fp AND m.source_hash=v.source_hash)",
            )
            .map_err(AppError::database)?
            .query_row(
                params![
                    account,
                    source,
                    revision,
                    width,
                    RECIPE,
                    MAX_VARIANT_BYTES as i64
                ],
                |r| r.get(0),
            )
            .optional()
            .map_err(AppError::database)
        })
        .ok()
        .flatten()
}

fn prune(db: &Connection, active_account: &str, current_source: &str) -> rusqlite::Result<()> {
    trim_leases(db, active_account, current_source)?;
    db.execute("UPDATE explore_artwork_sets SET pinned=account_fp=?1 AND EXISTS(SELECT 1 FROM explore_artwork_pins p
        WHERE p.account_fp=explore_artwork_sets.account_fp AND p.source_hash=explore_artwork_sets.source_hash)", [active_account])?;
    // Keep exactly the active and preceding revision; all bytes count against the same budget.
    db.execute("DELETE FROM explore_artwork_variants WHERE NOT EXISTS(SELECT 1 FROM explore_artwork_sets s
        WHERE s.account_fp=explore_artwork_variants.account_fp AND s.source_hash=explore_artwork_variants.source_hash
        AND (s.revision=explore_artwork_variants.revision OR s.previous_revision=explore_artwork_variants.revision)
        AND s.recipe=explore_artwork_variants.recipe)", [])?;
    let mut total: i64 = db.query_row(
        "SELECT COALESCE(SUM(byte_len),0) FROM explore_artwork_variants",
        [],
        |r| r.get(0),
    )?;
    if total <= MAX_ENCODED_BYTES {
        return Ok(());
    }
    let mut select = db.prepare_cached(
        "SELECT s.account_fp,s.source_hash,COALESCE(SUM(v.byte_len),0)
        FROM explore_artwork_sets s JOIN explore_artwork_variants v
        ON s.account_fp=v.account_fp AND s.source_hash=v.source_hash
        WHERE s.pinned=0 AND s.lease_until<=?1 GROUP BY s.account_fp,s.source_hash ORDER BY s.touched_at ASC",
    )?;
    let victims = select
        .query_map([now_secs()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (account, source, bytes) in victims {
        if total <= MAX_ENCODED_BYTES {
            break;
        }
        db.execute(
            "DELETE FROM explore_artwork_variants WHERE account_fp=?1 AND source_hash=?2",
            params![account, source],
        )?;
        db.execute(
            "DELETE FROM explore_artwork_sets WHERE account_fp=?1 AND source_hash=?2",
            params![account, source],
        )?;
        total -= bytes;
    }
    Ok(())
}

pub(super) fn lease(
    storage: &Storage,
    account: &str,
    source: &str,
    admit: impl FnOnce() -> bool,
) -> Result<bool> {
    storage.with_db(|db| {
        let now = now_secs();
        let active_lease: Option<i64> = db
            .prepare_cached(
                "SELECT lease_until FROM explore_artwork_sets WHERE account_fp=?1 AND source_hash=?2",
            )
            .map_err(AppError::database)?
            .query_row(params![account, source], |r| r.get(0))
            .optional()
            .map_err(AppError::database)?;
        if active_lease.is_some_and(|until| until > now + LEASE_SECS / 2) {
            return Ok(admit());
        }
        let tx=db.transaction().map_err(AppError::database)?;
        tx.execute("UPDATE explore_artwork_sets SET lease_until=?3,touched_at=?4 WHERE account_fp=?1 AND source_hash=?2",
            params![account,source,now+LEASE_SECS,now]).map_err(AppError::database)?;
        prune(&tx,account,source).map_err(AppError::database)?;
        if !admit() {return Ok(false);}
        tx.commit().map_err(AppError::database)?;
        Ok(true)
    })
}

fn trim_leases(db: &Connection, account: &str, current: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE explore_artwork_sets SET lease_until=0 WHERE account_fp<>?1",
        [account],
    )?;
    let mut select = db.prepare_cached(
        "SELECT s.source_hash,COALESCE(SUM(v.byte_len),0) FROM explore_artwork_sets s
        JOIN explore_artwork_variants v ON v.account_fp=s.account_fp AND v.source_hash=s.source_hash
        WHERE s.account_fp=?1 AND s.lease_until>?2
        AND NOT EXISTS(SELECT 1 FROM explore_artwork_pins p WHERE p.account_fp=s.account_fp AND p.source_hash=s.source_hash) GROUP BY s.source_hash
        ORDER BY (s.source_hash=?3) DESC,s.touched_at DESC,s.request_id DESC",
    )?;
    let leased = select
        .query_map(params![account, now_secs(), current], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut count, mut bytes) = (0_usize, 0_i64);
    for (source, cost) in leased {
        if source == current || (count < MAX_LEASE_SETS && bytes + cost <= MAX_LEASE_BYTES) {
            count += 1;
            bytes += cost;
        } else {
            db.execute("UPDATE explore_artwork_sets SET lease_until=0 WHERE account_fp=?1 AND source_hash=?2",params![account,source])?;
        }
    }
    Ok(())
}
