use super::super::cache::now_secs;
use super::MAX_ENCODED_BYTES;
use rusqlite::{Connection, params};

const MAX_LEASE_SETS: usize = 32;
const MAX_LEASE_BYTES: i64 = 16 * 1024 * 1024;
pub(super) const LEASE_SECS: i64 = 60;

pub(super) fn prune(
    db: &Connection,
    active_account: &str,
    current_source: &str,
) -> rusqlite::Result<()> {
    trim_leases(db, active_account, current_source)?;
    db.prepare_cached(
        "UPDATE explore_artwork_sets SET pinned=account_fp=?1 AND EXISTS(SELECT 1 FROM explore_artwork_pins p
         WHERE p.account_fp=explore_artwork_sets.account_fp AND p.source_hash=explore_artwork_sets.source_hash)",
    )?
    .execute([active_account])?;
    // Keep exactly the active and preceding revision; all bytes count against the same budget.
    db.prepare_cached(
        "DELETE FROM explore_artwork_variants WHERE NOT EXISTS(SELECT 1 FROM explore_artwork_sets s
         WHERE s.account_fp=explore_artwork_variants.account_fp AND s.source_hash=explore_artwork_variants.source_hash
         AND (s.revision=explore_artwork_variants.revision OR s.previous_revision=explore_artwork_variants.revision)
         AND s.recipe=explore_artwork_variants.recipe)",
    )?
    .execute([])?;
    let mut total: i64 = db
        .prepare_cached("SELECT COALESCE(SUM(byte_len),0) FROM explore_artwork_variants")?
        .query_row([], |r| r.get(0))?;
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
    let mut del_variants = db.prepare_cached(
        "DELETE FROM explore_artwork_variants WHERE account_fp=?1 AND source_hash=?2",
    )?;
    let mut del_sets = db.prepare_cached(
        "DELETE FROM explore_artwork_sets WHERE account_fp=?1 AND source_hash=?2",
    )?;
    for (account, source, bytes) in victims {
        if total <= MAX_ENCODED_BYTES {
            break;
        }
        del_variants.execute(params![account, source])?;
        del_sets.execute(params![account, source])?;
        total -= bytes;
    }
    Ok(())
}

fn trim_leases(db: &Connection, account: &str, current: &str) -> rusqlite::Result<()> {
    db.prepare_cached("UPDATE explore_artwork_sets SET lease_until=0 WHERE account_fp<>?1")?
        .execute([account])?;
    let mut select = db.prepare_cached(
        "SELECT s.source_hash,COALESCE(SUM(v.byte_len),0) FROM explore_artwork_sets s
         JOIN explore_artwork_variants v ON v.account_fp=s.account_fp AND v.source_hash=s.source_hash
         WHERE s.account_fp=?1 AND s.lease_until>?2
         AND NOT EXISTS(SELECT 1 FROM explore_artwork_pins p WHERE p.account_fp=s.account_fp AND p.source_hash=s.source_hash)
         GROUP BY s.source_hash
         ORDER BY (s.source_hash=?3) DESC,s.touched_at DESC,s.request_id DESC",
    )?;
    let leased = select
        .query_map(params![account, now_secs(), current], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut clear_lease = db.prepare_cached(
        "UPDATE explore_artwork_sets SET lease_until=0 WHERE account_fp=?1 AND source_hash=?2",
    )?;
    let (mut count, mut bytes) = (0_usize, 0_i64);
    for (source, cost) in leased {
        if source == current || (count < MAX_LEASE_SETS && bytes + cost <= MAX_LEASE_BYTES) {
            count += 1;
            bytes += cost;
        } else {
            clear_lease.execute(params![account, source])?;
        }
    }
    Ok(())
}
