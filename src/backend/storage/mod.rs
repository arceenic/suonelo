mod bookmarks;
mod patch;
mod repair;
mod settings;

pub use bookmarks::{Bookmark, BookmarkDto};
pub use patch::SettingsPatch;
#[cfg(test)]
pub use settings::{Appearance, DefaultHome};
pub use settings::{DownloadMode, MaxConnections, Settings, SettingsDto};

use crate::{
    error::{AppError, Result},
    media,
    platform::fs_kind::FsKind,
};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JournalPolicy {
    Wal,
    RollbackTruncate,
}

impl From<FsKind> for JournalPolicy {
    fn from(kind: FsKind) -> Self {
        match kind {
            FsKind::Local => Self::Wal,
            FsKind::RemoteOrNetwork => Self::RollbackTruncate,
        }
    }
}

impl JournalPolicy {
    pub fn for_path(path: &Path) -> Self {
        Self::from(FsKind::detect(path))
    }
}

struct StorageConnection {
    #[cfg(test)]
    path: PathBuf,
    journal_policy: JournalPolicy,
    db: Connection,
}

#[derive(Clone)]
pub struct Storage {
    inner: Arc<Mutex<Option<StorageConnection>>>,
}

pub const SCHEMA_VERSION: u32 = 8;

pub(crate) struct StartupStorage {
    pub(crate) storage: Storage,
    pub(crate) settings: Settings,
    pub(crate) repaired_settings_fields: Vec<String>,
    pub(crate) bookmarks: BTreeMap<u64, Bookmark>,
    pub(crate) next_id: u64,
    pub(crate) has_pending_stages: bool,
}

impl Storage {
    pub fn pending() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
        }
    }

    pub fn mount(&self, mounted: Self) {
        let next = mounted
            .inner
            .lock()
            .expect("storage connection mutex poisoned")
            .take();
        let mut slot = self
            .inner
            .lock()
            .expect("storage connection mutex poisoned");
        *slot = next;
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<PathBuf> {
        let slot = self
            .inner
            .lock()
            .expect("storage connection mutex poisoned");
        slot.as_ref().map(|conn| conn.path.clone())
    }

    #[cfg(test)]
    pub fn journal_policy(&self) -> Option<JournalPolicy> {
        let slot = self
            .inner
            .lock()
            .expect("storage connection mutex poisoned");
        slot.as_ref().map(|conn| conn.journal_policy)
    }

    #[cfg(test)]
    pub fn initialize(path: PathBuf) -> Result<(Self, Settings, BTreeMap<u64, Bookmark>, u64)> {
        let policy = JournalPolicy::for_path(&path);
        Self::initialize_with_policy(path, policy)
    }

    pub fn initialize_with_policy(
        path: PathBuf,
        journal_policy: JournalPolicy,
    ) -> Result<(Self, Settings, BTreeMap<u64, Bookmark>, u64)> {
        let startup = Self::initialize_with_startup_state(path, journal_policy)?;
        Ok((
            startup.storage,
            startup.settings,
            startup.bookmarks,
            startup.next_id,
        ))
    }

    pub(crate) fn initialize_with_startup_state(
        path: PathBuf,
        journal_policy: JournalPolicy,
    ) -> Result<StartupStorage> {
        let mut db = Connection::open(&path).map_err(AppError::database)?;
        #[cfg(not(test))]
        let _ = path;
        db.busy_timeout(Duration::from_secs(5))
            .map_err(AppError::database)?;
        let effective_policy = apply_journal_policy(&db, journal_policy)?;
        let fresh_db = ensure_schema(&mut db)?;
        crate::search::activity::load_clock(&db).map_err(AppError::database)?;
        let (settings, repaired_settings_fields) = repair::load_and_repair_settings(&db)?;
        let bookmarks = load_bookmarks(&db)?;
        let next_id = bookmarks.keys().next_back().map_or(1, |id| id + 1);
        let has_pending_stages = if fresh_db {
            false
        } else {
            query_pending_media_stages(&db)?
        };
        let storage = Self {
            inner: Arc::new(Mutex::new(Some(StorageConnection {
                #[cfg(test)]
                path,
                journal_policy: effective_policy,
                db,
            }))),
        };
        Ok(StartupStorage {
            storage,
            settings,
            repaired_settings_fields,
            bookmarks,
            next_id,
            has_pending_stages,
        })
    }

    pub(crate) fn has_pending_media_stages(&self) -> Result<bool> {
        self.with_db(|db| query_pending_media_stages(db))
    }

    pub fn checkpoint_and_copy_to(&self, dest: &Path) -> Result<()> {
        if !dest.is_absolute() || dest.components().any(|part| part == Component::ParentDir) {
            return Err(AppError::invalid(
                "storage",
                "Destination database path must be absolute without parent segments.",
            ));
        }
        self.with_conn(|conn| {
            if conn.journal_policy == JournalPolicy::Wal {
                conn.db
                    .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                    .map_err(AppError::database)?;
            }
            conn.db
                .execute("VACUUM INTO ?1", [dest.to_string_lossy().as_ref()])
                .map_err(AppError::database)?;
            fs::OpenOptions::new()
                .write(true)
                .open(dest)
                .and_then(|file| file.sync_all())
                .map_err(|_| {
                    AppError::new(
                        "storage",
                        "storage",
                        "Could not flush the copied profile database.",
                        true,
                    )
                })?;
            Ok(())
        })
    }

    fn with_conn<T>(
        &self,
        operation: impl FnOnce(&mut StorageConnection) -> Result<T>,
    ) -> Result<T> {
        let mut slot = self
            .inner
            .lock()
            .expect("storage connection mutex poisoned");
        let conn = slot.as_mut().ok_or_else(|| {
            AppError::new(
                "storage_not_ready",
                "storage",
                "Choose or reconnect a data folder first.",
                true,
            )
        })?;
        operation(conn)
    }

    pub(crate) fn with_db<T>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        self.with_conn(|conn| operation(&mut conn.db))
    }

    #[cfg(test)]
    pub(crate) fn open(&self) -> Result<Connection> {
        let path = self.path().ok_or_else(|| {
            AppError::new("storage_not_ready", "storage", "Storage not mounted.", true)
        })?;
        let db = Connection::open(path).map_err(AppError::database)?;
        db.busy_timeout(Duration::from_secs(5))
            .map_err(AppError::database)?;
        Ok(db)
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let encoded = encode(settings)?;
        self.with_db(|db| {
            let mut stmt = db
                .prepare_cached(
                    "INSERT INTO settings (id,value) VALUES (1,?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
                )
                .map_err(AppError::database)?;
            stmt.execute([encoded]).map_err(AppError::database)?;
            Ok(())
        })
    }

    pub fn save_bookmarks<'a>(
        &self,
        bookmarks: impl IntoIterator<Item = &'a Bookmark>,
    ) -> Result<()> {
        self.with_db(|db| {
            let tx = db.transaction().map_err(AppError::database)?;
            Self::write_bookmarks(&tx, bookmarks)?;
            tx.commit().map_err(AppError::database)
        })
    }

    fn write_bookmarks<'a>(
        tx: &Connection,
        bookmarks: impl IntoIterator<Item = &'a Bookmark>,
    ) -> Result<()> {
        let mut stmt = tx
            .prepare_cached(
                "INSERT INTO bookmarks (id,resource,value) VALUES (?1,?2,?3) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
            )
            .map_err(AppError::database)?;
        for bookmark in bookmarks {
            let id = i64::try_from(bookmark.dto.id)
                .map_err(|_| AppError::invalid("bookmarks", "The bookmark ID is out of range."))?;
            stmt.execute(params![id, encode(&bookmark.key)?, encode(bookmark)?])
                .map_err(AppError::database)?;
        }
        Ok(())
    }

    pub fn save_search_bookmarks(
        &self,
        bookmarks: &[Bookmark],
        removals: &[u64],
        credits: &[crate::search::activity::Credit],
    ) -> Result<()> {
        self.save_bookmarks_with_activity(
            bookmarks,
            removals,
            credits,
            crate::search::activity::event_time(),
        )
    }

    pub fn save_bookmarks_with_activity(
        &self,
        bookmarks: &[Bookmark],
        removals: &[u64],
        credits: &[crate::search::activity::Credit],
        at: i64,
    ) -> Result<()> {
        self.with_db(|db| {
            let tx = db.transaction().map_err(AppError::database)?;
            Self::write_bookmarks(&tx, bookmarks)?;
            if !removals.is_empty() {
                let mut delete_stmt = tx
                    .prepare_cached("DELETE FROM bookmarks WHERE id=?1")
                    .map_err(AppError::database)?;
                for id in removals.iter().filter_map(|id| i64::try_from(*id).ok()) {
                    delete_stmt.execute([id]).map_err(AppError::database)?;
                }
            }
            for credit in credits {
                crate::search::activity::record(&tx, credit, 1, at)?;
            }
            tx.commit().map_err(AppError::database)
        })
    }

    pub fn remove_bookmarks(&self, ids: &[u64]) -> Result<()> {
        self.with_db(|db| {
            let tx = db.transaction().map_err(AppError::database)?;
            {
                let mut stmt = tx
                    .prepare_cached("DELETE FROM bookmarks WHERE id=?1")
                    .map_err(AppError::database)?;
                for id in ids.iter().filter_map(|id| i64::try_from(*id).ok()) {
                    stmt.execute([id]).map_err(AppError::database)?;
                }
            }
            tx.commit().map_err(AppError::database)
        })
    }
}

pub(crate) fn apply_journal_policy(
    db: &Connection,
    policy: JournalPolicy,
) -> Result<JournalPolicy> {
    configure_journal_mode(db, policy, |conn| {
        conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        })
    })
}

fn configure_journal_mode(
    db: &Connection,
    policy: JournalPolicy,
    try_wal: impl FnOnce(&Connection) -> rusqlite::Result<String>,
) -> Result<JournalPolicy> {
    if policy == JournalPolicy::RollbackTruncate {
        db.execute_batch("PRAGMA journal_mode = TRUNCATE; PRAGMA synchronous = FULL;")
            .map_err(AppError::database)?;
        return Ok(JournalPolicy::RollbackTruncate);
    }
    match try_wal(db) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {
            db.execute_batch(
                "PRAGMA synchronous = NORMAL;
                 PRAGMA mmap_size = 67108864;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -16000;",
            )
            .map_err(AppError::database)?;
            Ok(JournalPolicy::Wal)
        }
        Ok(_) | Err(_) => {
            db.execute_batch("PRAGMA journal_mode = TRUNCATE; PRAGMA synchronous = FULL;")
                .map_err(AppError::database)?;
            Ok(JournalPolicy::RollbackTruncate)
        }
    }
}

fn ensure_schema(db: &mut Connection) -> Result<bool> {
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(AppError::database)?;
    if version > SCHEMA_VERSION {
        return Err(AppError::invalid(
            "storage",
            "This data folder needs a newer version of suonelo.",
        ));
    }
    if version < SCHEMA_VERSION {
        let tx = db.transaction().map_err(AppError::database)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS bookmarks (id INTEGER PRIMARY KEY, resource TEXT UNIQUE NOT NULL, value TEXT NOT NULL);"
        ).map_err(AppError::database)?;
        tx.execute_batch(crate::queue::JOURNAL_SCHEMA)
            .map_err(AppError::database)?;
        tx.execute_batch(media::RECEIPT_SCHEMA)
            .map_err(AppError::database)?;
        media::migrate_replacement_receipts(&tx).map_err(AppError::database)?;
        crate::search::activity::migrate(&tx, version).map_err(AppError::database)?;
        crate::search::recent::migrate(&tx).map_err(AppError::database)?;
        crate::explore::migrate_cache(&tx).map_err(AppError::database)?;
        crate::explore::ensure_artwork_indexes(&tx).map_err(AppError::database)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(AppError::database)?;
        tx.commit().map_err(AppError::database)?;
    }
    Ok(version == 0)
}

fn query_pending_media_stages(db: &Connection) -> Result<bool> {
    db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM media_stages) OR EXISTS(SELECT 1 FROM media_pending_updates)",
    )
    .map_err(AppError::database)?
    .query_row([], |row| row.get(0))
    .map_err(AppError::database)
}

fn load_bookmarks(db: &Connection) -> Result<BTreeMap<u64, Bookmark>> {
    let mut stmt = db
        .prepare("SELECT value FROM bookmarks ORDER BY id")
        .map_err(AppError::database)?;
    let mut bookmarks = BTreeMap::new();
    for row in stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(AppError::database)?
    {
        let bookmark: Bookmark = decode(&row.map_err(AppError::database)?)?;
        bookmarks.insert(bookmark.dto.id, bookmark);
    }
    Ok(bookmarks)
}

pub(super) fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|_| AppError::invalid("storage", "The stored record could not be encoded."))
}

fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|_| unreadable_record())
}

pub(super) fn unreadable_record() -> AppError {
    AppError::invalid(
        "storage",
        "The portable data folder contains an unreadable record.",
    )
}

#[cfg(test)]
mod tests;
