use crate::{
    qobuz::explore::{ExploreCategory, ExploreItem, ExploreItemKind},
    storage::Storage,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const EXPLORE_CACHE_TTL_SECS: i64 = 30 * 24 * 60 * 60;
#[cfg(test)]
const MAX_ARTWORK_ROWS: i64 = 400;
#[cfg(test)]
const MAX_ARTWORK_BYTES: i64 = 48 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct CachedFeedRecord {
    pub category: ExploreCategory,
    pub genres: Vec<u32>,
    pub items: Vec<ExploreItem>,
    pub total: Option<usize>,
    pub next_offset: usize,
    pub has_more: bool,
}

#[derive(Serialize, Deserialize)]
struct StoredExploreItem {
    id: String,
    kind: ExploreItemKind,
    title: String,
    byline: Option<String>,
    date: Option<String>,
    edition: Option<String>,
    award: Option<String>,
    genre_id: Option<u32>,
    genre: Option<String>,
    track_count: Option<u32>,
    duration: Option<u32>,
    bit_depth: Option<u32>,
    sample_rate: Option<f64>,
    hires: Option<bool>,
    explicit: Option<bool>,
    streamable: Option<bool>,
    description: Option<String>,
    artwork: Option<String>,
    detail_artwork: Option<String>,
}

impl From<&ExploreItem> for StoredExploreItem {
    fn from(item: &ExploreItem) -> Self {
        Self {
            id: item.id.clone(),
            kind: item.kind,
            title: item.title.clone(),
            byline: item.byline.clone(),
            date: item.date.clone(),
            edition: item.edition.clone(),
            award: item.award.clone(),
            genre_id: item.genre_id,
            genre: item.genre.clone(),
            track_count: item.track_count,
            duration: item.duration,
            bit_depth: item.bit_depth,
            sample_rate: item.sample_rate,
            hires: item.hires,
            explicit: item.explicit,
            streamable: item.streamable,
            description: item.description.clone(),
            artwork: item.artwork.clone(),
            detail_artwork: item.detail_artwork.clone(),
        }
    }
}

fn is_low_res_cached_artwork(kind: ExploreItemKind, url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    match kind {
        ExploreItemKind::Album => {
            stem.ends_with("_50") || stem.ends_with("_150") || stem.ends_with("_230")
        }
        ExploreItemKind::Playlist => {
            stem.contains("_rectangle_mini")
                || stem.ends_with("_mini")
                || stem.ends_with("-mini")
                || stem.ends_with("_150")
                || stem.ends_with("_300")
        }
    }
}

impl From<StoredExploreItem> for ExploreItem {
    fn from(s: StoredExploreItem) -> Self {
        let artwork = match (s.artwork, s.detail_artwork.as_ref()) {
            (Some(card), Some(detail)) if is_low_res_cached_artwork(s.kind, &card) => {
                Some(detail.clone())
            }
            (card, _) => card,
        };
        Self {
            id: s.id,
            kind: s.kind,
            title: s.title,
            byline: s.byline,
            date: s.date,
            edition: s.edition,
            award: s.award,
            genre_id: s.genre_id,
            genre: s.genre,
            track_count: s.track_count,
            duration: s.duration,
            bit_depth: s.bit_depth,
            sample_rate: s.sample_rate,
            hires: s.hires,
            explicit: s.explicit,
            streamable: s.streamable,
            description: s.description,
            artwork,
            detail_artwork: s.detail_artwork,
        }
    }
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

fn genres_key(genres: &[u32]) -> String {
    genres.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

pub(super) fn artwork_hash(url: &str, hires: bool) -> String {
    let mut hasher = Sha256::new();
    if hires {
        hasher.update(b"hires:");
    }
    hasher.update(url.as_bytes());
    hex::encode(hasher.finalize())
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
            let found = stmt
                .query_row(params![account_fp, cat_key, g_key, cutoff], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .optional()
                .map_err(crate::error::AppError::database)?;
            Ok(found)
        })
        .ok()
        .flatten()?;
    decode_feed_row(category, genres.to_vec(), row)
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
                .query_map(params![account_fp, g_key, cutoff], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .map_err(crate::error::AppError::database)?;
            let mut out = Vec::new();
            for row in mapped.flatten() {
                out.push(row);
            }
            Ok(out)
        })
        .unwrap_or_default();

    rows.into_iter()
        .filter_map(|(cat, items_json, total, next_offset, has_more)| {
            let category = parse_category(&cat)?;
            decode_feed_row(category, genres.to_vec(), (items_json, total, next_offset, has_more))
        })
        .collect()
}

fn decode_feed_row(
    category: ExploreCategory,
    genres: Vec<u32>,
    (items_json, total, next_offset, has_more): (String, Option<i64>, i64, i64),
) -> Option<CachedFeedRecord> {
    let stored: Vec<StoredExploreItem> = serde_json::from_str(&items_json).ok()?;
    Some(CachedFeedRecord {
        category,
        genres,
        items: stored.into_iter().map(Into::into).collect(),
        total: total.and_then(|n| usize::try_from(n).ok()),
        next_offset: usize::try_from(next_offset).ok()?,
        has_more: has_more != 0,
    })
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
    let stored: Vec<StoredExploreItem> = record.items.iter().map(Into::into).collect();
    let Ok(items_json) = serde_json::to_string(&stored) else { return };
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
            stmt.execute(params![account_fp, cat_key, g_key, items_json, total, next_offset, has_more, now])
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

#[cfg(test)]
pub(super) fn load_artwork(storage: &Storage, url: &str, hires: bool) -> Option<String> {
    let hash = artwork_hash(url, hires);
    let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
    storage
        .with_db(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT data_uri FROM explore_artwork_cache WHERE url_hash=?1 AND fetched_at>?2
                     AND byte_len>0 AND byte_len<=?3 AND length(data_uri)<=?3",
                )
                .map_err(crate::error::AppError::database)?;
            stmt.query_row(params![hash, cutoff, (8_i64*1024*1024+2)/3*4+64], |r| r.get::<_, String>(0))
                .optional()
                .map_err(crate::error::AppError::database)
        })
        .ok()
        .flatten()
}

pub(super) fn latest_legacy_artwork(storage:&Storage,url:&str)->Option<String> {
    let standard=artwork_hash(url,false);let hires=artwork_hash(url,true);
    storage.with_db(|db| {
        db.prepare_cached("SELECT data_uri FROM explore_artwork_cache
            WHERE url_hash IN (?1,?2) AND fetched_at>?3 AND byte_len>0 AND byte_len<=?4 AND length(data_uri)<=?4
            ORDER BY fetched_at DESC,CASE WHEN url_hash=?2 THEN 1 ELSE 0 END DESC LIMIT 1")
            .map_err(crate::error::AppError::database)?.query_row(params![standard,hires,now_secs()-EXPLORE_CACHE_TTL_SECS,(8_i64*1024*1024+2)/3*4+64],|row|row.get(0))
            .optional().map_err(crate::error::AppError::database)
    }).ok().flatten()
}

#[cfg(test)]
pub(super) fn save_artwork(storage: &Storage, url: &str, hires: bool, data_uri: &str) {
    let hash = artwork_hash(url, hires);
    let byte_len = i64::try_from(data_uri.len()).unwrap_or(0);
    let now = now_secs();
    let _ = storage.with_db(|db| {
        let tx = db.transaction().map_err(crate::error::AppError::database)?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO explore_artwork_cache (url_hash, data_uri, byte_len, fetched_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(url_hash) DO UPDATE SET
                        data_uri=excluded.data_uri,
                        byte_len=excluded.byte_len,
                        fetched_at=excluded.fetched_at",
                )
                .map_err(crate::error::AppError::database)?;
            stmt.execute(params![hash, data_uri, byte_len, now])
                .map_err(crate::error::AppError::database)?;
        }
        prune_artwork(&tx).map_err(crate::error::AppError::database)?;
        tx.commit().map_err(crate::error::AppError::database)
    });
}

#[cfg(test)]
fn prune_artwork(tx: &Connection) -> rusqlite::Result<()> {
    let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
    let mut expire = tx.prepare_cached("DELETE FROM explore_artwork_cache WHERE fetched_at<=?1")?;
    expire.execute([cutoff])?;
    let (mut count, mut total_bytes): (i64, i64) = tx.query_row(
        "SELECT COUNT(*), COALESCE(SUM(byte_len), 0) FROM explore_artwork_cache",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if count <= MAX_ARTWORK_ROWS && total_bytes <= MAX_ARTWORK_BYTES {
        return Ok(());
    }
    let mut select = tx.prepare_cached(
        "SELECT url_hash, byte_len FROM explore_artwork_cache ORDER BY fetched_at ASC",
    )?;
    let victims: Vec<(String, i64)> = select
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .flatten()
        .collect();
    let mut del = tx.prepare_cached("DELETE FROM explore_artwork_cache WHERE url_hash=?1")?;
    for (hash, bytes) in victims {
        if count <= MAX_ARTWORK_ROWS && total_bytes <= MAX_ARTWORK_BYTES {
            break;
        }
        del.execute([hash])?;
        count -= 1;
        total_bytes -= bytes;
    }
    Ok(())
}

pub(crate) fn clear_feeds(storage: &Storage) {
    let _ = storage.with_db(|db| {
        db.execute("DELETE FROM explore_feed_cache", [])
            .map_err(crate::error::AppError::database)?;
        Ok(())
    });
}


pub(super) fn register_cached_roots(storage: &Storage, account: &str) {
    let records = load_all_feeds_for_genres(storage, account, &[]);
    if records.is_empty() {
        return;
    }
    let _ = storage.with_db(|db| {
        let tx = db.transaction().map_err(crate::error::AppError::database)?;
        for record in &records {
            super::artwork::register_items(
                &tx,
                account,
                &record.items,
                Some(category_key(record.category)),
            )
            .map_err(crate::error::AppError::database)?;
        }
        tx.commit().map_err(crate::error::AppError::database)
    });
}
