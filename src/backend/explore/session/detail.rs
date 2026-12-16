use super::{CachedFeed, ExploreSession};
use crate::explore::{ExploreDetail, FEED_TTL};
use crate::qobuz::explore::{EXPLORE_PAGE_SIZE, ExploreCategory, ExploreItem, ExploreItemKind};
use std::{
    borrow::Borrow,
    hash::{Hash, Hasher},
    time::Instant,
};

pub(super) struct CachedEntry<T> {
    pub(super) value: T,
    pub(super) fetched_at: Instant,
    pub(super) used_at: Instant,
}

pub(super) trait FeedLookup {
    fn key(&self) -> (ExploreCategory, &[u32]);
}

impl PartialEq for dyn FeedLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn FeedLookup + '_ {}

impl Hash for dyn FeedLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> Borrow<dyn FeedLookup + 'a> for (ExploreCategory, Vec<u32>) {
    fn borrow(&self) -> &(dyn FeedLookup + 'a) {
        self
    }
}

impl FeedLookup for (ExploreCategory, Vec<u32>) {
    fn key(&self) -> (ExploreCategory, &[u32]) {
        (self.0, &self.1)
    }
}

pub(super) struct FeedKeyRef<'a>(pub(super) ExploreCategory, pub(super) &'a [u32]);

impl FeedLookup for FeedKeyRef<'_> {
    fn key(&self) -> (ExploreCategory, &[u32]) {
        (self.0, self.1)
    }
}

pub(super) trait DetailLookup {
    fn key(&self) -> (ExploreItemKind, &str);
}

impl PartialEq for dyn DetailLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn DetailLookup + '_ {}

impl Hash for dyn DetailLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> Borrow<dyn DetailLookup + 'a> for (ExploreItemKind, String) {
    fn borrow(&self) -> &(dyn DetailLookup + 'a) {
        self
    }
}

impl DetailLookup for (ExploreItemKind, String) {
    fn key(&self) -> (ExploreItemKind, &str) {
        (self.0, &self.1)
    }
}

struct DetailKeyRef<'a>(ExploreItemKind, &'a str);

impl DetailLookup for DetailKeyRef<'_> {
    fn key(&self) -> (ExploreItemKind, &str) {
        (self.0, self.1)
    }
}

impl ExploreSession {
    pub(in crate::explore) fn close_detail(&mut self) {
        self.open_detail = None;
        self.prune();
    }

    pub(in crate::explore) fn cached_detail(
        &mut self,
        kind: ExploreItemKind,
        id: &str,
        now: Instant,
    ) -> Option<ExploreDetail> {
        let lookup: &dyn DetailLookup = &DetailKeyRef(kind, id);
        let entry = self.details.get_mut(lookup)?;
        let is_open = self
            .open_detail
            .as_ref()
            .is_some_and(|open| open.0 == kind && open.1 == id);
        if now.duration_since(entry.fetched_at) >= FEED_TTL && !is_open {
            self.details.remove(lookup);
            return None;
        }
        entry.used_at = now;
        self.open_detail = Some((kind, id.to_owned()));
        Some(entry.value.clone())
    }

    pub(in crate::explore) fn store_detail(&mut self, detail: ExploreDetail, now: Instant) {
        self.ensure_artwork_session();
        let key = (detail.item.kind, detail.item.id.clone());
        self.open_detail = Some(key.clone());
        self.details.insert(
            key,
            CachedEntry {
                value: detail,
                fetched_at: now,
                used_at: now,
            },
        );
        self.prune();
    }

    pub(in crate::explore) fn detail_tracks(
        &self,
        kind: ExploreItemKind,
        id: &str,
    ) -> Option<&Vec<crate::qobuz::search::Row>> {
        let lookup: &dyn DetailLookup = &DetailKeyRef(kind, id);
        self.details.get(lookup).map(|d| &d.value.tracks)
    }

    pub(in crate::explore) fn find_item(
        &self,
        kind: ExploreItemKind,
        id: &str,
    ) -> Option<&ExploreItem> {
        let lookup: &dyn DetailLookup = &DetailKeyRef(kind, id);
        self.details.get(lookup).map(|e| &e.value.item).or_else(|| {
            self.feeds
                .values()
                .flat_map(|f| f.value.items.iter())
                .find(|i| i.kind == kind && i.id == id)
        })
    }

    pub(in crate::explore) fn artwork_url_ref(
        &self,
        kind: ExploreItemKind,
        id: &str,
        hires: bool,
    ) -> Option<&str> {
        let item = self.find_item(kind, id)?;
        if hires {
            item.detail_artwork.as_deref().or(item.artwork.as_deref())
        } else {
            item.artwork.as_deref()
        }
    }

    pub(in crate::explore) fn artwork_target(
        &self,
        kind: ExploreItemKind,
        id: &str,
        detail: bool,
    ) -> Option<(String, bool)> {
        let item = self.find_item(kind, id)?;
        let hires_url = item.detail_artwork.as_deref().or(item.artwork.as_deref());
        let selected = if detail {
            hires_url
        } else {
            item.artwork.as_deref()
        }?;
        let shared_hires = hires_url == Some(selected);
        Some((selected.to_owned(), shared_hires))
    }

    #[cfg_attr(not(test), expect(dead_code))]
    pub(in crate::explore) fn artwork_url(
        &self,
        kind: ExploreItemKind,
        id: &str,
        hires: bool,
    ) -> Option<String> {
        self.artwork_url_ref(kind, id, hires).map(str::to_owned)
    }

    pub(super) fn prune(&mut self) {
        prune_feeds(&mut self.feeds, self.active_feed.as_ref());
        prune_details(&mut self.details, self.open_detail.as_ref());
    }
}

fn prune_feeds(
    feeds: &mut std::collections::HashMap<(ExploreCategory, Vec<u32>), CachedEntry<CachedFeed>>,
    active_feed: Option<&(ExploreCategory, Vec<u32>)>,
) {
    // Five unfiltered roots stay warm; only the active shelf retains its full history.
    while feeds
        .keys()
        .filter(|(_, genres)| !genres.is_empty())
        .count()
        > 5
    {
        let victim = feeds
            .iter()
            .filter(|(key, _)| !key.1.is_empty() && Some(*key) != active_feed)
            .min_by_key(|(_, entry)| entry.used_at)
            .map(|(key, _)| key.clone());
        let Some(key) = victim else {
            break;
        };
        feeds.remove(&key);
    }
    for (key, entry) in feeds {
        if Some(key) != active_feed {
            entry.value.items.truncate(EXPLORE_PAGE_SIZE);
        }
    }
}

fn prune_details(
    details: &mut std::collections::HashMap<(ExploreItemKind, String), CachedEntry<ExploreDetail>>,
    open_detail: Option<&(ExploreItemKind, String)>,
) {
    while details.len() > 4 {
        let victim = details
            .iter()
            .filter(|(key, _)| Some(*key) != open_detail)
            .min_by_key(|(_, entry)| entry.used_at)
            .map(|(key, _)| key.clone());
        let Some(key) = victim else {
            break;
        };
        details.remove(&key);
    }
    // Artwork URLs live only in these retained items, never in independent growing maps.
}
