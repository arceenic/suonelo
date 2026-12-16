use crate::{
    error::{AppError, Result},
    storage::Storage,
};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

pub const RECENT_SEARCH_LIMIT: usize = 20;
const MAX_QUERY_CHARS: usize = 512;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentSearch {
    pub query: String,
    pub used_at_us: i64,
}

pub fn migrate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS profile_recent_searches (
            normalized_query TEXT PRIMARY KEY,
            display_query TEXT NOT NULL,
            last_used_us INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_recent_searches_last_used
            ON profile_recent_searches(last_used_us DESC);
        ",
    )
}

pub(crate) fn normalize_recent_query(raw: &str) -> Option<(String, String)> {
    if raw.is_ascii() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if !trimmed.bytes().any(|b| b.is_ascii_control()) {
            let clamped = &trimmed[..trimmed.len().min(MAX_QUERY_CHARS)];
            let display = clamped.trim_end();
            if display.is_empty() {
                return None;
            }
            return Some((display.to_ascii_lowercase(), display.to_owned()));
        }
    }
    let stripped: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    let display: String = trimmed.nfc().take(MAX_QUERY_CHARS).collect();
    let display = display.trim().to_owned();
    if display.is_empty() {
        return None;
    }
    let key: String = display.to_lowercase().nfc().collect();
    Some((key, display))
}

impl Storage {
    pub fn list_recent_searches(&self) -> Result<Vec<RecentSearch>> {
        self.with_db(|db| {
            let mut stmt = db
                .prepare_cached(
                    "SELECT display_query, last_used_us
                     FROM profile_recent_searches
                     ORDER BY last_used_us DESC
                     LIMIT ?1",
                )
                .map_err(AppError::database)?;
            let rows = stmt
                .query_map([RECENT_SEARCH_LIMIT as i64], |row| {
                    Ok(RecentSearch {
                        query: row.get(0)?,
                        used_at_us: row.get(1)?,
                    })
                })
                .map_err(AppError::database)?;
            let mut items = Vec::new();
            for entry in rows {
                items.push(entry.map_err(AppError::database)?);
            }
            Ok(items)
        })
    }

    pub fn record_recent_search(&self, query: &str) -> Result<()> {
        let Some((key, display)) = normalize_recent_query(query) else {
            return Err(AppError::invalid("search", "Enter a search query."));
        };
        let at = super::activity::event_time();
        self.with_db(|db| {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(AppError::database)?;
            {
                let mut upsert = tx
                    .prepare_cached(
                        "INSERT INTO profile_recent_searches(normalized_query, display_query, last_used_us)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(normalized_query) DO UPDATE SET
                             display_query = excluded.display_query,
                             last_used_us = excluded.last_used_us",
                    )
                    .map_err(AppError::database)?;
                upsert
                    .execute(params![key, display, at])
                    .map_err(AppError::database)?;
            }
            {
                let mut prune = tx
                    .prepare_cached(
                        "DELETE FROM profile_recent_searches
                         WHERE normalized_query NOT IN (
                             SELECT normalized_query FROM profile_recent_searches
                             ORDER BY last_used_us DESC
                             LIMIT ?1
                         )",
                    )
                    .map_err(AppError::database)?;
                prune
                    .execute([RECENT_SEARCH_LIMIT as i64])
                    .map_err(AppError::database)?;
            }
            tx.commit().map_err(AppError::database)
        })
    }

    pub fn remove_recent_search(&self, query: &str) -> Result<()> {
        let Some((key, _)) = normalize_recent_query(query) else {
            return Ok(());
        };
        self.with_db(|db| {
            let mut stmt = db
                .prepare_cached("DELETE FROM profile_recent_searches WHERE normalized_query = ?1")
                .map_err(AppError::database)?;
            stmt.execute([key]).map_err(AppError::database)?;
            Ok(())
        })
    }

    pub fn clear_recent_searches(&self) -> Result<()> {
        self.with_db(|db| {
            let mut stmt = db
                .prepare_cached("DELETE FROM profile_recent_searches")
                .map_err(AppError::database)?;
            stmt.execute([]).map_err(AppError::database)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::activity::Credit;

    fn test_storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.sqlite");
        let (storage, ..) = Storage::initialize(path).unwrap();
        storage
            .with_db(|db| migrate(db).map_err(AppError::database))
            .unwrap();
        (dir, storage)
    }

    #[test]
    fn migrates_from_v4_preserving_existing_tables_and_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile.sqlite");
        let (storage, ..) = Storage::initialize(path).unwrap();
        let credit = Credit {
            artist: "10".into(),
            release: "alb1".into(),
        };
        storage.record_search_activity([&credit], 2, 100).unwrap();
        storage
            .with_db(|db| {
                db.execute("INSERT INTO settings(id, value) VALUES (1, '{}')", [])
                    .unwrap();
                db.execute(
                    "INSERT INTO bookmarks(id, resource, value) VALUES (1, 'res', '{}')",
                    [],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO media_receipts VALUES ('k', 'audio', '1', 'opts', 'sha')",
                    [],
                )
                .unwrap();
                db.execute_batch(
                    "DROP TABLE IF EXISTS profile_recent_searches; PRAGMA user_version = 4;",
                )
                .unwrap();
                let ver: u32 = db
                    .pragma_query_value(None, "user_version", |r| r.get(0))
                    .unwrap();
                assert_eq!(ver, 4);
                let tx = db.transaction().unwrap();
                migrate(&tx).unwrap();
                tx.pragma_update(None, "user_version", 5u32).unwrap();
                tx.commit().unwrap();
                let next_ver: u32 = db
                    .pragma_query_value(None, "user_version", |r| r.get(0))
                    .unwrap();
                assert_eq!(next_ver, 5);
                let settings_cnt: i64 = db
                    .query_row("SELECT count(*) FROM settings", [], |r| r.get(0))
                    .unwrap();
                let bm_cnt: i64 = db
                    .query_row("SELECT count(*) FROM bookmarks", [], |r| r.get(0))
                    .unwrap();
                let rc_cnt: i64 = db
                    .query_row("SELECT count(*) FROM media_receipts", [], |r| r.get(0))
                    .unwrap();
                assert_eq!((settings_cnt, bm_cnt, rc_cnt), (1, 1, 1));
                Ok(())
            })
            .unwrap();
        assert_eq!(storage.search_scores().unwrap().1, 1);
    }

    #[test]
    fn deduplicates_nfd_nfc_enforces_20_cap_and_rejects_blank_queries() {
        let (_dir, storage) = test_storage();
        assert!(storage.record_recent_search("").is_err());
        assert!(storage.record_recent_search("   \n\t\x07 ").is_err());

        storage
            .record_recent_search("  \x07caf\u{0065}\u{0301}  ")
            .unwrap();
        storage.record_recent_search("Miles Davis").unwrap();
        storage.record_recent_search("Café").unwrap();
        let list = storage.list_recent_searches().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].query, "Café");
        assert_eq!(list[1].query, "Miles Davis");

        for i in 0..25 {
            storage
                .record_recent_search(&format!("Query {i:02}"))
                .unwrap();
        }
        let capped = storage.list_recent_searches().unwrap();
        assert_eq!(capped.len(), 20);
        assert_eq!(capped[0].query, "Query 24");
        assert_eq!(capped[19].query, "Query 05");

        storage.remove_recent_search("query 24").unwrap();
        let after_remove = storage.list_recent_searches().unwrap();
        assert_eq!(after_remove.len(), 19);
        assert_eq!(after_remove[0].query, "Query 23");

        storage.clear_recent_searches().unwrap();
        assert!(storage.list_recent_searches().unwrap().is_empty());
    }
}
