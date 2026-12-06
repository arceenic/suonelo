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
}

#[derive(Clone)]
struct CachedFeed {
    items: Vec<ExploreItem>,
    total: Option<usize>,
    next_offset: usize,
    has_more: bool,
}

#[derive(Default)]
pub struct ExploreSession {
    sequence: u64,
    cancel: CancellationToken,
    feeds: HashMap<(ExploreCategory, Vec<u32>), CachedEntry<CachedFeed>>,
    details: HashMap<(ExploreItemKind, String), CachedEntry<ExploreDetail>>,
    artwork: HashMap<(ExploreItemKind, String), String>,
    detail_artwork: HashMap<(ExploreItemKind, String), String>,
}

impl ExploreSession {
    pub(crate) fn cancel_pending(&mut self) {
        self.cancel.cancel();
    }

    pub fn clear(&mut self) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.feeds.clear();
        self.details.clear();
        self.artwork.clear();
        self.detail_artwork.clear();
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

    fn record_artwork(&mut self, item: &ExploreItem) {
        if let Some(url) = &item.artwork {
            self.artwork
                .insert((item.kind, item.id.clone()), url.clone());
        }
        if let Some(url) = &item.detail_artwork {
            self.detail_artwork
                .insert((item.kind, item.id.clone()), url.clone());
        }
    }

    pub(super) fn cached_feed(
        &mut self,
        cat: ExploreCategory,
        genres: &[u32],
        now: Instant,
    ) -> Option<ExploreFeed> {
        let key = (cat, genres.to_vec());
        let entry = self.feeds.get(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.feeds.remove(&key);
            return None;
        }
        Some(ExploreFeed {
            category: cat,
            genres: key.1,
            items: entry.value.items.clone(),
            total: entry.value.total,
            next_offset: entry.value.next_offset,
            has_more: entry.value.has_more,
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
            && existing.value.items.len() >= items.len()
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
                    items,
                    total,
                    next_offset,
                    has_more,
                },
                fetched_at: now,
            },
        );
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
            entry.value.total = total.or(entry.value.total);
            entry.value.next_offset = next_offset;
            entry.value.has_more = has_more;
            entry.fetched_at = now;
        } else {
            self.feeds.insert(
                key,
                CachedEntry {
                    value: CachedFeed {
                        items: page_items.to_vec(),
                        total,
                        next_offset,
                        has_more,
                    },
                    fetched_at: now,
                },
            );
        }
    }

    pub(super) fn cached_detail(
        &mut self,
        kind: ExploreItemKind,
        id: &str,
        now: Instant,
    ) -> Option<ExploreDetail> {
        let key = (kind, id.to_owned());
        let entry = self.details.get(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.details.remove(&key);
            return None;
        }
        Some(entry.value.clone())
    }

    pub(super) fn store_detail(&mut self, detail: ExploreDetail, now: Instant) {
        self.record_artwork(&detail.item);
        self.details.insert(
            (detail.item.kind, detail.item.id.clone()),
            CachedEntry {
                value: detail,
                fetched_at: now,
            },
        );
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
        if hires {
            self.detail_artwork
                .get(&(kind, id.to_owned()))
                .cloned()
                .or_else(|| {
                    self.find_item(kind, id)
                        .and_then(|i| i.detail_artwork.clone())
                })
                .or_else(|| self.artwork_url(kind, id, false))
        } else {
            self.artwork
                .get(&(kind, id.to_owned()))
                .cloned()
                .or_else(|| self.find_item(kind, id).and_then(|i| i.artwork.clone()))
        }
    }
}
