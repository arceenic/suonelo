mod detail;

use super::{ExploreDetail, ExploreFeed, FEED_TTL, cache::CachedFeedRecord, prefetch, stale};
use crate::{
    error::Result,
    qobuz::explore::{EXPLORE_PAGE_SIZE, ExploreCategory, ExploreItem, ExploreItemKind},
};
use detail::{CachedEntry, FeedKeyRef, FeedLookup};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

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

// Legacy records contain unique visible items plus one final raw cursor, not page boundaries.
// Cache-only cursors are JS-safe and never sent upstream; the final slice restores the raw cursor.
pub(super) const CACHED_OFFSET: usize = 1 << 32;

impl ExploreSession {
    pub(super) fn root_artwork_targets(
        &self,
        category: ExploreCategory,
        ids: &[String],
    ) -> Result<Vec<super::artwork::Target>> {
        let lookup: &dyn FeedLookup = &FeedKeyRef(category, &[]);
        let entry = self.feeds.get(lookup).ok_or_else(stale)?;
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

    pub(super) fn begin_prefetch(&mut self, epoch: u64, now: Instant) -> Option<CancellationToken> {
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

    fn ensure_artwork_session(&mut self) {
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
        let lookup: &dyn FeedLookup = &FeedKeyRef(cat, genres);
        let entry = self.feeds.get_mut(lookup)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.feeds.remove(lookup);
            self.prune();
            return None;
        }
        if start >= entry.value.items.len() && start != 0 {
            return None;
        }
        entry.used_at = now;
        let end = start
            .saturating_add(EXPLORE_PAGE_SIZE)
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
                let lookup: &dyn FeedLookup = &FeedKeyRef(c, genres);
                self.feeds
                    .get(lookup)
                    .is_some_and(|e| now.duration_since(e.fetched_at) < FEED_TTL)
            })
            .count()
    }

    pub(super) fn feed_record(
        &self,
        cat: ExploreCategory,
        genres: &[u32],
    ) -> Option<CachedFeedRecord> {
        let lookup: &dyn FeedLookup = &FeedKeyRef(cat, genres);
        self.feeds.get(lookup).map(|e| CachedFeedRecord {
            category: cat,
            genres: genres.to_vec(),
            items: e.value.items.clone(),
            total: e.value.total,
            next_offset: e.value.next_offset,
            has_more: e.value.has_more,
        })
    }

    #[expect(clippy::too_many_arguments)]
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
        let lookup: &dyn FeedLookup = &FeedKeyRef(cat, &genres);
        if let Some(existing) = self.feeds.get(lookup)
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
                let lookup: &dyn FeedLookup = &FeedKeyRef(cat, genres);
                self.feeds.get(lookup).is_some_and(|e| {
                    now.duration_since(e.fetched_at) < FEED_TTL && e.value.items.is_empty()
                })
            })
            .collect()
    }

    #[expect(clippy::too_many_arguments)]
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
        if !items.is_empty() {
            self.ensure_artwork_session();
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

    #[expect(clippy::too_many_arguments)]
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
        if !page_items.is_empty() {
            self.ensure_artwork_session();
        }
        let lookup: &dyn FeedLookup = &FeedKeyRef(cat, &genres);
        if let Some(entry) = self.feeds.get_mut(lookup) {
            let mut seen: HashSet<(ExploreItemKind, &str)> = entry
                .value
                .items
                .iter()
                .map(|i| (i.kind, i.id.as_str()))
                .collect();
            let mut to_push = Vec::with_capacity(page_items.len());
            for (idx, item) in page_items.iter().enumerate() {
                if seen.insert((item.kind, item.id.as_str())) {
                    to_push.push(idx);
                }
            }
            drop(seen);
            entry.value.items.reserve(to_push.len());
            for idx in to_push {
                entry.value.items.push(page_items[idx].clone());
            }
            entry.value.cached_len = entry.value.items.len();
            entry.used_at = now;
            entry.value.total = total.or(entry.value.total);
            entry.value.next_offset = next_offset;
            entry.value.has_more = has_more;
            entry.fetched_at = now;
        } else {
            self.feeds.insert(
                (cat, genres),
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
}

#[cfg(test)]
mod tests;
