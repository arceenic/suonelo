pub(crate) mod diagnostics;
pub(crate) mod pins;
mod request;
mod serving;
mod source;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
};

use serde::Serialize;
use tokio::sync::{Notify, Semaphore, watch};

use super::{
    artwork_store::{self, StoredSet},
    artwork_worker::CpuWorker,
};
use crate::{
    error::Result,
    media::explore_artwork::{Ladder, SourceClass},
    qobuz::explore::{ExploreItem, ExploreItemKind, validate_qobuz_artwork_url},
};

pub use request::artwork;
pub(crate) use serving::register;

#[derive(Clone, Debug)]
pub(super) struct Target {
    pub url: String,
    pub source: Arc<str>,
    pub hires: bool,
    pub ladder: Ladder,
    pub first_viewport: bool,
}

impl Target {
    pub fn new(url: &str, kind: ExploreItemKind, hires: bool) -> Option<Self> {
        let url = validate_qobuz_artwork_url(url)?;
        let ladder = if kind == ExploreItemKind::Playlist {
            Ladder::Playlist
        } else {
            Ladder::Album
        };
        let source: Arc<str> = Arc::from(artwork_store::source_hash(&url, ladder));
        Some(Self {
            url,
            source,
            hires: hires || kind == ExploreItemKind::Playlist,
            ladder,
            first_viewport: false,
        })
    }

    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub(super) fn class(&self) -> SourceClass {
        if self.hires {
            SourceClass::Hires
        } else {
            SourceClass::Standard
        }
    }
}

pub(super) fn targets(items: &[ExploreItem]) -> Vec<Target> {
    let mut result = Vec::with_capacity(items.len());
    // Each feed's first two rows precede its tail; playlist card/detail compositions stay distinct.
    for (index, item) in items.iter().enumerate() {
        let card = item
            .artwork
            .as_deref()
            .and_then(|url| Target::new(url, item.kind, false));
        let same_detail = item.detail_artwork.is_some() && item.detail_artwork == item.artwork;
        if let Some(mut target) = card {
            target.first_viewport = index < crate::qobuz::explore::EXPLORE_PAGE_SIZE;
            if same_detail {
                target.hires = true;
            }
            result.push(target);
            if same_detail {
                continue;
            }
        }
        if let Some(target) = item
            .detail_artwork
            .as_deref()
            .and_then(|url| Target::new(url, item.kind, true))
        {
            result.push(target);
        }
    }
    result
}

type SharedResult = Option<Option<StoredSet>>;
struct Flight {
    identity: i64,
    foreground: Arc<AtomicBool>,
    hires: Arc<AtomicBool>,
    admission_cancel: tokio_util::sync::CancellationToken,
    sender: watch::Sender<SharedResult>,
}

pub(crate) struct ArtworkService {
    flights: Mutex<HashMap<(u64, Arc<str>), Flight>>,
    next: AtomicI64,
    network: Semaphore,
    owners: Semaphore,
    background_owners: Semaphore,
    background_sources: Semaphore,
    priority_changed: Notify,
    pub(super) io: Arc<Semaphore>,
    pub(crate) serving: Arc<Semaphore>,
    pub(crate) cpu: Arc<CpuWorker>,
    source_micros: AtomicU64,
    fetch_micros: AtomicU64,
    commit_micros: AtomicU64,
}

impl Default for ArtworkService {
    fn default() -> Self {
        Self {
            flights: Mutex::new(HashMap::new()),
            next: AtomicI64::new(1),
            network: Semaphore::new(4),
            owners: Semaphore::new(16),
            background_owners: Semaphore::new(15),
            background_sources: Semaphore::new(3),
            priority_changed: Notify::new(),
            io: Arc::new(Semaphore::new(16)),
            serving: Arc::new(Semaphore::new(8)),
            cpu: Arc::default(),
            source_micros: AtomicU64::new(0),
            fetch_micros: AtomicU64::new(0),
            commit_micros: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtworkVariant {
    pub width: u32,
    pub height: u32,
    pub encoded_bytes: usize,
    pub url: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreArtwork {
    pub revision: String,
    pub variants: Vec<ArtworkVariant>,
}

impl ArtworkService {
    fn identity(&self) -> i64 {
        // In-memory flight identity only; publication order uses a durable SQLite ticket.
        self.next.fetch_add(1, Ordering::Relaxed)
    }
}

pub(super) fn key(kind: ExploreItemKind, id: &str) -> String {
    format!(
        "{}:{id}",
        if kind == ExploreItemKind::Playlist {
            "playlist"
        } else {
            "album"
        }
    )
}

pub(super) fn plan_targets(raw: Vec<Target>) -> Vec<Target> {
    let mut indices = HashMap::<Arc<str>, usize>::with_capacity(raw.len());
    let mut result = Vec::<Target>::with_capacity(raw.len());
    for target in raw {
        if let Some(&index) = indices.get(&target.source) {
            result[index].hires |= target.hires;
            result[index].first_viewport |= target.first_viewport;
        } else {
            indices.insert(target.source.clone(), result.len());
            result.push(target);
        }
    }
    result.sort_by_key(|target| !target.first_viewport);
    result
}

pub(super) fn register_items(
    db: &rusqlite::Connection,
    account: &str,
    items: &[ExploreItem],
    category: Option<&str>,
) -> rusqlite::Result<()> {
    if let Some(category) = category {
        db.prepare_cached("DELETE FROM explore_artwork_pins WHERE account_fp=?1 AND category=?2")?
            .execute(rusqlite::params![account, category])?;
    }
    let mut membership = db.prepare_cached(
        "INSERT INTO explore_artwork_membership VALUES (?1,?2,?3,?4)
        ON CONFLICT(account_fp,item_key,role) DO UPDATE SET source_hash=excluded.source_hash
        WHERE explore_artwork_membership.source_hash<>excluded.source_hash",
    )?;
    let mut pin_stmt = category
        .map(|_| db.prepare_cached("INSERT OR IGNORE INTO explore_artwork_pins VALUES (?1,?2,?3)"))
        .transpose()?;
    let pin_count = if category == Some("playlists") { 6 } else { 12 };
    for (index, item) in items.iter().enumerate() {
        let item_key = key(item.kind, &item.id);
        let card_target = item
            .artwork
            .as_deref()
            .and_then(|url| Target::new(url, item.kind, false));
        if let Some(target) = &card_target {
            let source = target.source();
            membership.execute(rusqlite::params![account, &item_key, "card", source])?;
            if index < pin_count
                && let (Some(category), Some(stmt)) = (category, pin_stmt.as_mut())
            {
                stmt.execute(rusqlite::params![account, category, source])?;
            }
        }
        let detail_url = item.detail_artwork.as_deref().or(item.artwork.as_deref());
        let same_url = detail_url.is_some() && detail_url == item.artwork.as_deref();
        let detail_source = if same_url {
            card_target.as_ref().map(|t| t.source.clone())
        } else {
            detail_url
                .and_then(|url| Target::new(url, item.kind, true))
                .map(|t| t.source)
        };
        if let Some(source) = detail_source.as_deref() {
            membership.execute(rusqlite::params![account, &item_key, "detail", source])?;
        }
    }
    Ok(())
}

pub(super) async fn ensure(
    app: &Arc<crate::app::App>,
    target: Target,
    epoch: u64,
    foreground: bool,
) -> Result<Option<StoredSet>> {
    request::ensure(app, target, epoch, foreground).await
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "artwork-qualification"))]
pub(crate) mod qualification;
