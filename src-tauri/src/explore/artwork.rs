pub(crate) mod diagnostics;
pub(crate) mod pins;
mod request;
mod serving;
mod source;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI64, AtomicU64, Ordering},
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
    pub hires: bool,
    pub ladder: Ladder,
    pub first_viewport: bool,
}

impl Target {
    pub fn new(url: &str, kind: ExploreItemKind, hires: bool) -> Option<Self> {
        Some(Self {
            url: validate_qobuz_artwork_url(url)?,
            hires: hires || kind == ExploreItemKind::Playlist,
            ladder: if kind == ExploreItemKind::Playlist {
                Ladder::Playlist
            } else {
                Ladder::Album
            },
            first_viewport: false,
        })
    }
    pub(super) fn source(&self) -> String {
        artwork_store::source_hash(&self.url, self.ladder)
    }
    fn class(&self) -> SourceClass {
        if self.hires {
            SourceClass::Hires
        } else {
            SourceClass::Standard
        }
    }
}

pub(super) fn targets(items: &[ExploreItem]) -> Vec<Target> {
    let mut result = Vec::new();
    // Each feed's first two rows precede its tail; playlist card/detail compositions stay distinct.
    for (index, item) in items.iter().enumerate() {
        if let Some(mut target) = item
            .artwork
            .as_deref()
            .and_then(|url| Target::new(url, item.kind, false))
        {
            target.first_viewport = index < crate::qobuz::explore::EXPLORE_PAGE_SIZE;
            result.push(target);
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
    foreground: bool,
    hires: bool,
    admission_cancel: tokio_util::sync::CancellationToken,
    sender: watch::Sender<SharedResult>,
}

pub(crate) struct ArtworkService {
    flights: Mutex<HashMap<(u64, String), Flight>>,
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
    let mut indices = HashMap::<String, usize>::new();
    let mut result = Vec::<Target>::new();
    for target in raw {
        let source = target.source();
        if let Some(index) = indices.get(&source) {
            result[*index].hires |= target.hires;
            result[*index].first_viewport |= target.first_viewport;
        } else {
            indices.insert(source, result.len());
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
        db.execute(
            "DELETE FROM explore_artwork_pins WHERE account_fp=?1 AND category=?2",
            rusqlite::params![account, category],
        )?;
    }
    for (index, item) in items.iter().enumerate() {
        for detail in [false, true] {
            let url = if detail {
                item.detail_artwork.as_ref().or(item.artwork.as_ref())
            } else {
                item.artwork.as_ref()
            };
            let Some(target) = url.and_then(|url| Target::new(url, item.kind, detail)) else {
                continue;
            };
            let source = target.source();
            artwork_store::record_membership(
                db,
                account,
                &key(item.kind, &item.id),
                if detail { "detail" } else { "card" },
                &source,
            )?;
            let pin_count = if category == Some("playlists") { 6 } else { 12 };
            if !detail
                && index < pin_count
                && let Some(category) = category
            {
                db.execute(
                    "INSERT OR IGNORE INTO explore_artwork_pins VALUES (?1,?2,?3)",
                    rusqlite::params![account, category, source],
                )?;
            }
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
