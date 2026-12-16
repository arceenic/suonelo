mod codec;

use crate::{
    qobuz::explore::{ExploreCategory, ExploreItem},
    storage::Storage,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    borrow::Cow,
    fmt::Write,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const EXPLORE_CACHE_TTL_SECS: i64 = 30 * 24 * 60 * 60;

#[cfg(test)]
pub(in crate::explore) use codec::test_support::{load_artwork, save_artwork};
pub(in crate::explore) use codec::{artwork_hash, latest_legacy_artwork};

#[derive(Clone, Debug)]
pub(super) struct CachedFeedRecord {
    pub category: ExploreCategory,
    pub genres: Vec<u32>,
    pub items: Vec<ExploreItem>,
    pub total: Option<usize>,
    pub next_offset: usize,
    pub has_more: bool,
}

pub(crate) fn migrate(tx: &Connection) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS explore_feed_cache (
            account_fp TEXT NOT NULL,
            category TEXT NOT NULL,
            genres TEXT NOT NULL,
            items_json TEXT NOT NULL,
            total INTEGER,
            next_offset INTEGER NOT NULL,
            has_more INTEGER NOT NULL,
            fetched_at INTEGER NOT NULL,
            PRIMARY KEY (account_fp, category, genres)
        );
        CREATE TABLE IF NOT EXISTS explore_artwork_cache (
            url_hash TEXT PRIMARY KEY,
            data_uri TEXT NOT NULL,
            byte_len INTEGER NOT NULL,
            fetched_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_explore_artwork_fetched
            ON explore_artwork_cache (fetched_at);",
    )?;
    super::artwork_store::migrate(tx)
}

pub(crate) fn ensure_artwork_indexes(db: &Connection) -> rusqlite::Result<()> {
    super::artwork_store::ensure_indexes(db)
}

pub(super) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(super) fn category_key(category: ExploreCategory) -> &'static str {
    match category {
        ExploreCategory::NewReleases => "new_releases",
        ExploreCategory::Playlists => "playlists",
        ExploreCategory::Essentials => "essentials",
        ExploreCategory::TopAlbums => "top_albums",
        ExploreCategory::Awards => "awards",
    }
}

fn parse_category(raw: &str) -> Option<ExploreCategory> {
    match raw {
        "new_releases" => Some(ExploreCategory::NewReleases),
        "playlists" => Some(ExploreCategory::Playlists),
        "essentials" => Some(ExploreCategory::Essentials),
        "top_albums" => Some(ExploreCategory::TopAlbums),
        "awards" => Some(ExploreCategory::Awards),
        _ => None,
    }
}

fn genres_key(genres: &[u32]) -> Cow<'static, str> {
    if genres.is_empty() {
        return Cow::Borrowed("");
    }
    let mut out = String::with_capacity(genres.len().saturating_mul(6));
    for (idx, genre) in genres.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{genre}");
    }
    Cow::Owned(out)
}

pub(super) fn load_feed(
    storage: &Storage,
    account_fp: &str,
    category: ExploreCategory,
    genres: &[u32],
) -> Option<CachedFeedRecord> {
    let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
    let cat_key = category_key(category);
    let g_key = genres_key(genres);
    let row = storage
        .with_db(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT items_json, total, next_offset, has_more FROM explore_feed_cache
                     WHERE account_fp=?1 AND category=?2 AND genres=?3 AND fetched_at>?4",
                )
                .map_err(crate::error::AppError::database)?;
            stmt.query_row(params![account_fp, cat_key, g_key.as_ref(), cutoff], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })
            .optional()
            .map_err(crate::error::AppError::database)
        })
        .ok()
        .flatten()?;
    codec::decode_feed_row(category, genres.to_vec(), row)
}

pub(super) fn load_all_feeds_for_genres(
    storage: &Storage,
    account_fp: &str,
    genres: &[u32],
) -> Vec<CachedFeedRecord> {
    let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
    let g_key = genres_key(genres);
    let rows = storage
        .with_db(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT category, items_json, total, next_offset, has_more FROM explore_feed_cache
                     WHERE account_fp=?1 AND genres=?2 AND fetched_at>?3",
                )
                .map_err(crate::error::AppError::database)?;
            let mapped = stmt
                .query_map(params![account_fp, g_key.as_ref(), cutoff], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(crate::error::AppError::database)?;
            Ok(mapped.flatten().collect::<Vec<_>>())
        })
        .unwrap_or_default();

    rows.into_iter()
        .filter_map(|(cat, items_json, total, next_offset, has_more)| {
            let category = parse_category(&cat)?;
            codec::decode_feed_row(
                category,
                genres.to_vec(),
                (items_json, total, next_offset, has_more),
            )
        })
        .collect()
}

pub(super) fn save_feed(storage: &Storage, account_fp: &str, record: &CachedFeedRecord) {
    save_feed_with_registered(storage, account_fp, record, &record.items, true);
}

pub(super) fn save_feed_page(
    storage: &Storage,
    account_fp: &str,
    record: &CachedFeedRecord,
    page_items: &[ExploreItem],
    replace_pins: bool,
) {
    save_feed_with_registered(storage, account_fp, record, page_items, replace_pins);
}

fn save_feed_with_registered(
    storage: &Storage,
    account_fp: &str,
    record: &CachedFeedRecord,
    items_to_register: &[ExploreItem],
    replace_pins: bool,
) {
    let Some(items_json) = codec::encode_items(&record.items) else {
        return;
    };
    let cat_key = category_key(record.category);
    let g_key = genres_key(&record.genres);
    let total = record.total.and_then(|n| i64::try_from(n).ok());
    let next_offset = i64::try_from(record.next_offset).unwrap_or(0);
    let has_more = i64::from(record.has_more);
    let now = now_secs();
    let _ = storage.with_db(|db| {
        let tx = db.transaction().map_err(crate::error::AppError::database)?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO explore_feed_cache
                        (account_fp, category, genres, items_json, total, next_offset, has_more, fetched_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(account_fp, category, genres) DO UPDATE SET
                        items_json=excluded.items_json,
                        total=excluded.total,
                        next_offset=excluded.next_offset,
                        has_more=excluded.has_more,
                        fetched_at=excluded.fetched_at",
                )
                .map_err(crate::error::AppError::database)?;
            stmt.execute(params![
                account_fp,
                cat_key,
                g_key.as_ref(),
                items_json,
                total,
                next_offset,
                has_more,
                now
            ])
            .map_err(crate::error::AppError::database)?;
        }
        super::artwork::register_items(
            &tx,
            account_fp,
            items_to_register,
            (replace_pins && record.genres.is_empty()).then_some(cat_key),
        )
        .map_err(crate::error::AppError::database)?;
        tx.commit().map_err(crate::error::AppError::database)
    });
}

pub(crate) fn clear_feeds(storage: &Storage) {
    let _ = storage.with_db(|db| {
        db.prepare_cached("DELETE FROM explore_feed_cache")
            .map_err(crate::error::AppError::database)?
            .execute([])
            .map_err(crate::error::AppError::database)?;
        Ok(())
    });
}

pub(super) fn register_roots(
    storage: &Storage,
    account: &str,
    roots: &[(ExploreCategory, Vec<ExploreItem>)],
) {
    if roots.is_empty() {
        return;
    }
    let _ = storage.with_db(|db| {
        let tx = db.transaction().map_err(crate::error::AppError::database)?;
        for (category, items) in roots {
            super::artwork::register_items(&tx, account, items, Some(category_key(*category)))
                .map_err(crate::error::AppError::database)?;
        }
        tx.commit().map_err(crate::error::AppError::database)
    });
}
