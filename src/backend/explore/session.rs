use super::{ExploreDetail, ExploreFeed, FEED_TTL, cache::CachedFeedRecord, prefetch, stale};
use crate::{
    error::Result,
    qobuz::explore::{ExploreCategory, ExploreItem, ExploreItemKind},
};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

struct CachedEntry<T> {
    value: T,
    fetched_at: Instant,
    used_at: Instant,
}

#[derive(Clone)]
struct CachedFeed {
    items: Vec<ExploreItem>,
    cached_len: usize,
    total: Option<usize>,
    next_offset: usize,
    has_more: bool,
}

#[derive(Default)]
pub struct ExploreSession {
    artwork_session: Option<String>,
    sequence: u64,
    cancel: CancellationToken,
    prefetch_cancel: CancellationToken,
    last_prefetch: Option<(u64, Instant)>,
    feeds: HashMap<(ExploreCategory, Vec<u32>), CachedEntry<CachedFeed>>,
    details: HashMap<(ExploreItemKind, String), CachedEntry<ExploreDetail>>,
    active_feed: Option<(ExploreCategory, Vec<u32>)>,
    open_detail: Option<(ExploreItemKind, String)>,
}

impl ExploreSession {
    pub(super) fn root_artwork_targets(
        &self,
        category: ExploreCategory,
        ids: &[String],
    ) -> Result<Vec<super::artwork::Target>> {
        let entry = self.feeds.get(&(category, Vec::new())).ok_or_else(stale)?;
        super::artwork::pins::root_targets(&entry.value.items, ids)
    }
    pub(super) fn artwork_session(&self) -> String {
        self.artwork_session.clone().unwrap_or_default()
    }
    pub(crate) fn cancel_pending(&mut self) {
        self.cancel.cancel();
        self.cancel_prefetch();
    }

    pub(crate) fn cancel_prefetch(&mut self) {
        self.prefetch_cancel.cancel();
        self.prefetch_cancel = CancellationToken::new();
        self.last_prefetch = None;
    }

    pub(super) fn begin_prefetch(
        &mut self,
        epoch: u64,
        now: Instant,
    ) -> Option<CancellationToken> {
        if let Some((prev_epoch, at)) = self.last_prefetch
            && prev_epoch == epoch
            && now.duration_since(at) < FEED_TTL
        {
            return None;
        }
        self.prefetch_cancel.cancel();
        self.prefetch_cancel = CancellationToken::new();
        self.last_prefetch = Some((epoch, now));
        Some(self.prefetch_cancel.clone())
    }

    pub fn clear(&mut self) {
        self.artwork_session = None;
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.cancel_prefetch();
        self.feeds.clear();
        self.details.clear();
        self.active_feed = None;
        self.open_detail = None;
    }

    pub(super) fn start(&mut self, sequence: u64) -> Result<CancellationToken> {
        if sequence <= self.sequence {
            return Err(stale());
        }
        self.sequence = sequence;
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        Ok(self.cancel.clone())
    }

    pub(super) fn check(&self, sequence: u64) -> Result<()> {
        (sequence == self.sequence && !self.cancel.is_cancelled())
            .then_some(())
            .ok_or_else(stale)
    }

    fn record_artwork(&mut self, _item: &ExploreItem) {
        if self.artwork_session.is_none() {
            self.artwork_session = Some(hex::encode(rand::random::<[u8; 32]>()));
        }
    }

    pub(super) fn cached_feed(
        &mut self,
        cat: ExploreCategory,
        genres: &[u32],
        now: Instant,
    ) -> Option<ExploreFeed> {
        self.cached_page(cat, genres, 0, now)
    }

    pub(super) fn select_feed(&mut self, cat: ExploreCategory, genres: &[u32]) {
        self.active_feed = Some((cat, genres.to_vec()));
        self.open_detail = None;
        self.prune();
    }

    pub(super) fn cached_page(
        &mut self,
        cat: ExploreCategory,
        genres: &[u32],
        offset: usize,
        now: Instant,
    ) -> Option<ExploreFeed> {
        let start = if offset == 0 {
            0
        } else {
            offset.checked_sub(CACHED_OFFSET)?
        };
        let key = (cat, genres.to_vec());
        let entry = self.feeds.get_mut(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.feeds.remove(&key);
            self.prune();
            return None;
        }
        if start >= entry.value.items.len() && start != 0 {
            return None;
        }
        entry.used_at = now;
        let end = start
            .saturating_add(crate::qobuz::explore::EXPLORE_PAGE_SIZE)
            .min(entry.value.items.len());
        let cached_tail = end < entry.value.cached_len;
        Some(ExploreFeed {
            category: cat,
            genres: genres.to_vec(),
            items: entry.value.items[start..end].to_vec(),
            total: entry.value.total,
            next_offset: if cached_tail {
                CACHED_OFFSET + end
            } else {
                entry.value.next_offset
            },
            has_more: cached_tail || entry.value.has_more,
            cached: true,
        })
    }

    pub(super) fn fresh_feed_count(&self, genres: &[u32], now: Instant) -> usize {
        prefetch::ALL_CATEGORIES
            .iter()
            .filter(|&&c| {
                self.feeds
                    .get(&(c, genres.to_vec()))
                    .is_some_and(|e| now.duration_since(e.fetched_at) < FEED_TTL)
            })
            .count()
    }

    pub(super) fn feed_record(
        &self,
        cat: ExploreCategory,
        genres: &[u32],
    ) -> Option<CachedFeedRecord> {
        self.feeds
            .get(&(cat, genres.to_vec()))
            .map(|e| CachedFeedRecord {
                category: cat,
                genres: genres.to_vec(),
                items: e.value.items.clone(),
                total: e.value.total,
                next_offset: e.value.next_offset,
                has_more: e.value.has_more,
            })
    }

    pub(super) fn hydrate_feed(
        &mut self,
        cat: ExploreCategory,
        genres: Vec<u32>,
        items: Vec<ExploreItem>,
        total: Option<usize>,
        next_offset: usize,
        has_more: bool,
        now: Instant,
    ) {
        let key = (cat, genres.clone());
        if let Some(existing) = self.feeds.get(&key)
            && now.duration_since(existing.fetched_at) < FEED_TTL
        {
            return;
        }
        self.store_feed(cat, genres, items, total, next_offset, has_more, now);
    }

    pub(super) fn known_empty_categories(
        &self,
        genres: &[u32],
        now: Instant,
    ) -> Vec<ExploreCategory> {
        prefetch::ALL_CATEGORIES
            .into_iter()
            .filter(|&cat| {
                self.feeds.get(&(cat, genres.to_vec())).is_some_and(|e| {
                    now.duration_since(e.fetched_at) < FEED_TTL && e.value.items.is_empty()
                })
            })
            .collect()
    }

    pub(super) fn store_feed(
        &mut self,
        cat: ExploreCategory,
        genres: Vec<u32>,
        items: Vec<ExploreItem>,
        total: Option<usize>,
        next_offset: usize,
        has_more: bool,
        now: Instant,
    ) {
        for item in &items {
            self.record_artwork(item);
        }
        self.feeds.insert(
            (cat, genres),
            CachedEntry {
                value: CachedFeed {
                    cached_len: items.len(),
                    items,
                    total,
                    next_offset,
                    has_more,
                },
                fetched_at: now,
                used_at: now,
            },
        );
        self.prune();
    }

    pub(super) fn append_feed(
        &mut self,
        cat: ExploreCategory,
        genres: Vec<u32>,
        page_items: &[ExploreItem],
        total: Option<usize>,
        next_offset: usize,
        has_more: bool,
        now: Instant,
    ) {
        for item in page_items {
            self.record_artwork(item);
        }
        let key = (cat, genres);
        if let Some(entry) = self.feeds.get_mut(&key) {
            let mut seen: HashSet<(ExploreItemKind, String)> = entry
                .value
                .items
                .iter()
                .map(|i| (i.kind, i.id.clone()))
                .collect();
            for item in page_items {
                if seen.insert((item.kind, item.id.clone())) {
                    entry.value.items.push(item.clone());
                }
            }
            entry.value.cached_len = entry.value.items.len();
            entry.used_at = now;
            entry.value.total = total.or(entry.value.total);
            entry.value.next_offset = next_offset;
            entry.value.has_more = has_more;
            entry.fetched_at = now;
        } else {
            self.feeds.insert(
                key,
                CachedEntry {
                    value: CachedFeed {
                        cached_len: page_items.len(),
                        items: page_items.to_vec(),
                        total,
                        next_offset,
                        has_more,
                    },
                    fetched_at: now,
                    used_at: now,
                },
            );
        }
        self.prune();
    }

    pub(super) fn close_detail(&mut self) {
        self.open_detail = None;
        self.prune();
    }

    pub(super) fn cached_detail(
        &mut self,
        kind: ExploreItemKind,
        id: &str,
        now: Instant,
    ) -> Option<ExploreDetail> {
        let key = (kind, id.to_owned());
        let entry = self.details.get_mut(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL
            && self.open_detail.as_ref() != Some(&key)
        {
            self.details.remove(&key);
            return None;
        }
        entry.used_at = now;
        self.open_detail = Some(key);
        Some(entry.value.clone())
    }

    pub(super) fn store_detail(&mut self, detail: ExploreDetail, now: Instant) {
        self.record_artwork(&detail.item);
        self.open_detail = Some((detail.item.kind, detail.item.id.clone()));
        self.details.insert(
            (detail.item.kind, detail.item.id.clone()),
            CachedEntry {
                value: detail,
                fetched_at: now,
                used_at: now,
            },
        );
        self.prune();
    }

    pub(super) fn detail_tracks(
        &self,
        kind: ExploreItemKind,
        id: &str,
    ) -> Option<&Vec<crate::qobuz::search::Row>> {
        self.details
            .get(&(kind, id.to_owned()))
            .map(|d| &d.value.tracks)
    }

    pub(super) fn find_item(&self, kind: ExploreItemKind, id: &str) -> Option<&ExploreItem> {
        self.details
            .get(&(kind, id.to_owned()))
            .map(|e| &e.value.item)
            .or_else(|| {
                self.feeds
                    .values()
                    .flat_map(|f| f.value.items.iter())
                    .find(|i| i.kind == kind && i.id == id)
            })
    }

    pub(super) fn artwork_url(
        &self,
        kind: ExploreItemKind,
        id: &str,
        hires: bool,
    ) -> Option<String> {
        let item = self.find_item(kind, id)?;
        if hires {
            item.detail_artwork.clone().or_else(|| item.artwork.clone())
        } else {
            item.artwork.clone()
        }
    }

    fn prune(&mut self) {
        // Five unfiltered roots stay warm; only the active shelf retains its full history.
        while self
            .feeds
            .keys()
            .filter(|(_, genres)| !genres.is_empty())
            .count()
            > 5
        {
            let victim = self
                .feeds
                .iter()
                .filter(|(key, _)| !key.1.is_empty() && Some(*key) != self.active_feed.as_ref())
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(key, _)| key.clone());
            if let Some(key) = victim {
                self.feeds.remove(&key);
            } else {
                break;
            }
        }
        for (key, entry) in &mut self.feeds {
            if Some(key) != self.active_feed.as_ref() {
                entry
                    .value
                    .items
                    .truncate(crate::qobuz::explore::EXPLORE_PAGE_SIZE);
            }
        }
        while self.details.len() > 4 {
            let victim = self
                .details
                .iter()
                .filter(|(key, _)| Some(*key) != self.open_detail.as_ref())
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(key, _)| key.clone());
            if let Some(key) = victim {
                self.details.remove(&key);
            } else {
                break;
            }
        }
        // Artwork URLs live only in these retained items, never in independent growing maps.
    }
}

// Legacy records contain unique visible items plus one final raw cursor, not page boundaries.
// Cache-only cursors are JS-safe and never sent upstream; the final slice restores the raw cursor.
pub(super) const CACHED_OFFSET: usize = 1 << 32;

#[cfg(test)]
mod tests;
