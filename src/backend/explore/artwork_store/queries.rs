use super::prune::{LEASE_SECS, prune as prune_sets};
use super::{MAX_VARIANT_BYTES, StoredSet, StoredVariant};
use crate::{
    error::{AppError, Result},
    explore::cache::{EXPLORE_CACHE_TTL_SECS, now_secs},
    media::explore_artwork::{RECIPE, Timings, Variant, VariantSet},
    storage::Storage,
};
use rusqlite::{OptionalExtension, params};

/// Public URL-derived content may be copied only after the receiving account's own
/// feed/role membership establishes the exact source. Donor URLs/namespaces never escape.
pub(in crate::explore) fn reusable(
    storage: &Storage,
    account: &str,
    source: &str,
) -> Option<VariantSet> {
    storage
        .with_db(|db| {
            let donor: Option<(String, String, u32)> = db
                .prepare_cached(
                    "SELECT account_fp,revision,variant_count
                     FROM explore_artwork_sets WHERE source_hash=?1 AND account_fp<>?2 AND recipe=?3
                     AND fetched_at>?4 AND variant_count BETWEEN 1 AND 4
                     AND EXISTS(SELECT 1 FROM explore_artwork_membership WHERE account_fp=?2 AND source_hash=?1)
                     ORDER BY fetched_at DESC,request_id DESC LIMIT 1",
                )
                .map_err(AppError::database)?
                .query_row(
                    params![source, account, RECIPE, now_secs() - EXPLORE_CACHE_TTL_SECS],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(AppError::database)?;
            let Some((donor, revision, count)) = donor else {
                return Ok(None);
            };
            let mut stmt = db
                .prepare_cached(
                    "SELECT width,height,jpeg FROM explore_artwork_variants
                     WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4 AND byte_len>0
                     AND byte_len<=?5 AND length(jpeg)=byte_len ORDER BY width LIMIT 4",
                )
                .map_err(AppError::database)?;
            let variants = stmt
                .query_map(
                    params![donor, source, revision, RECIPE, MAX_VARIANT_BYTES as i64],
                    |r| {
                        Ok(Variant {
                            width: r.get(0)?,
                            height: r.get(1)?,
                            jpeg: r.get(2)?,
                        })
                    },
                )
                .map_err(AppError::database)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(AppError::database)?;
            if variants.len() != count as usize {
                return Ok(None);
            }
            Ok(Some(VariantSet {
                revision,
                variants,
                timings: Timings::default(),
            }))
        })
        .ok()
        .flatten()
}

pub(in crate::explore) fn load(
    storage: &Storage,
    account: &str,
    source: &str,
) -> Option<StoredSet> {
    storage
        .with_db(|db| {
            let active: Option<(String, u32)> = db
                .prepare_cached(
                    "SELECT revision,variant_count FROM explore_artwork_sets
                     WHERE account_fp=?1 AND source_hash=?2 AND recipe=?3 AND fetched_at>?4",
                )
                .map_err(AppError::database)?
                .query_row(
                    params![account, source, RECIPE, now_secs() - EXPLORE_CACHE_TTL_SECS],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(AppError::database)?;
            let Some((revision, count)) = active else {
                return Ok(None);
            };
            let mut stmt = db
                .prepare_cached(
                    "SELECT width,height,byte_len FROM explore_artwork_variants
                     WHERE account_fp=?1 AND source_hash=?2 AND revision=?3 AND recipe=?4 ORDER BY width",
                )
                .map_err(AppError::database)?;
            let variants = stmt
                .query_map(params![account, source, revision, RECIPE], |r| {
                    Ok(StoredVariant {
                        width: r.get(0)?,
                        height: r.get(1)?,
                        encoded_bytes: r.get::<_, u32>(2)? as usize,
                    })
                })
                .map_err(AppError::database)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(AppError::database)?;
            if variants.is_empty() || variants.len() != count as usize {
                return Ok(None);
            }
            let now = now_secs();
            db.prepare_cached(
                "UPDATE explore_artwork_sets SET touched_at=?3
                 WHERE account_fp=?1 AND source_hash=?2 AND touched_at<?4",
            )
            .map_err(AppError::database)?
            .execute(params![account, source, now, now - 30])
            .map_err(AppError::database)?;
            Ok(Some(StoredSet { revision, variants }))
        })
        .ok()
        .flatten()
}

pub(in crate::explore) fn read_jpeg(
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

pub(in crate::explore) fn lease(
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
        let tx = db.transaction().map_err(AppError::database)?;
        tx.prepare_cached(
            "UPDATE explore_artwork_sets SET lease_until=?3,touched_at=?4 WHERE account_fp=?1 AND source_hash=?2",
        )
        .map_err(AppError::database)?
        .execute(params![account, source, now + LEASE_SECS, now])
        .map_err(AppError::database)?;
        prune_sets(&tx, account, source).map_err(AppError::database)?;
        if !admit() {
            return Ok(false);
        }
        tx.commit().map_err(AppError::database)?;
        Ok(true)
    })
}
