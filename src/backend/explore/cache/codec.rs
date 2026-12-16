use super::{CachedFeedRecord, EXPLORE_CACHE_TTL_SECS, now_secs};
use crate::{
    qobuz::explore::{ExploreCategory, ExploreItem, ExploreItemKind},
    storage::Storage,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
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

#[derive(Serialize)]
struct StoredExploreItemRef<'a> {
    id: &'a str,
    kind: ExploreItemKind,
    title: &'a str,
    byline: Option<&'a str>,
    date: Option<&'a str>,
    edition: Option<&'a str>,
    award: Option<&'a str>,
    genre_id: Option<u32>,
    genre: Option<&'a str>,
    track_count: Option<u32>,
    duration: Option<u32>,
    bit_depth: Option<u32>,
    sample_rate: Option<f64>,
    hires: Option<bool>,
    explicit: Option<bool>,
    streamable: Option<bool>,
    description: Option<&'a str>,
    artwork: Option<&'a str>,
    detail_artwork: Option<&'a str>,
}

impl<'a> From<&'a ExploreItem> for StoredExploreItemRef<'a> {
    fn from(item: &'a ExploreItem) -> Self {
        Self {
            id: &item.id,
            kind: item.kind,
            title: &item.title,
            byline: item.byline.as_deref(),
            date: item.date.as_deref(),
            edition: item.edition.as_deref(),
            award: item.award.as_deref(),
            genre_id: item.genre_id,
            genre: item.genre.as_deref(),
            track_count: item.track_count,
            duration: item.duration,
            bit_depth: item.bit_depth,
            sample_rate: item.sample_rate,
            hires: item.hires,
            explicit: item.explicit,
            streamable: item.streamable,
            description: item.description.as_deref(),
            artwork: item.artwork.as_deref(),
            detail_artwork: item.detail_artwork.as_deref(),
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

pub(super) fn encode_items(items: &[ExploreItem]) -> Option<String> {
    let stored: Vec<StoredExploreItemRef<'_>> = items.iter().map(Into::into).collect();
    serde_json::to_string(&stored).ok()
}

pub(super) fn decode_feed_row(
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

pub(in crate::explore) fn artwork_hash(url: &str, hires: bool) -> String {
    let mut hasher = Sha256::new();
    if hires {
        hasher.update(b"hires:");
    }
    hasher.update(url.as_bytes());
    hex::encode(hasher.finalize())
}

pub(in crate::explore) fn latest_legacy_artwork(storage: &Storage, url: &str) -> Option<String> {
    let standard = artwork_hash(url, false);
    let hires = artwork_hash(url, true);
    storage
        .with_db(|db| {
            db.prepare_cached(
                "SELECT data_uri FROM explore_artwork_cache
                 WHERE url_hash IN (?1,?2) AND fetched_at>?3
                   AND byte_len>0 AND byte_len<=?4 AND length(data_uri)<=?4
                 ORDER BY fetched_at DESC, CASE WHEN url_hash=?2 THEN 1 ELSE 0 END DESC
                 LIMIT 1",
            )
            .map_err(crate::error::AppError::database)?
            .query_row(
                params![
                    standard,
                    hires,
                    now_secs() - EXPLORE_CACHE_TTL_SECS,
                    (8_i64 * 1024 * 1024 + 2) / 3 * 4 + 64
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(crate::error::AppError::database)
        })
        .ok()
        .flatten()
}

#[cfg(test)]
pub(super) mod test_support {
    use super::{EXPLORE_CACHE_TTL_SECS, artwork_hash, now_secs};
    use crate::storage::Storage;
    use rusqlite::{Connection, OptionalExtension, params};

    const MAX_ARTWORK_ROWS: i64 = 400;
    const MAX_ARTWORK_BYTES: i64 = 48 * 1024 * 1024;

    pub(in crate::explore) fn load_artwork(
        storage: &Storage,
        url: &str,
        hires: bool,
    ) -> Option<String> {
        let hash = artwork_hash(url, hires);
        let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
        storage
            .with_db(|db| {
                let mut stmt = db
                    .prepare_cached(
                        "SELECT data_uri FROM explore_artwork_cache
                         WHERE url_hash=?1 AND fetched_at>?2
                           AND byte_len>0 AND byte_len<=?3 AND length(data_uri)<=?3",
                    )
                    .map_err(crate::error::AppError::database)?;
                stmt.query_row(
                    params![hash, cutoff, (8_i64 * 1024 * 1024 + 2) / 3 * 4 + 64],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(crate::error::AppError::database)
            })
            .ok()
            .flatten()
    }

    pub(in crate::explore) fn save_artwork(
        storage: &Storage,
        url: &str,
        hires: bool,
        data_uri: &str,
    ) {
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

    fn prune_artwork(tx: &Connection) -> rusqlite::Result<()> {
        let cutoff = now_secs().saturating_sub(EXPLORE_CACHE_TTL_SECS);
        let mut expire =
            tx.prepare_cached("DELETE FROM explore_artwork_cache WHERE fetched_at<=?1")?;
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
}
