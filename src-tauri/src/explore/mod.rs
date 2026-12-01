mod submit;
#[cfg(test)]
mod tests;

pub use submit::{ExploreSubmissionReport, ExploreSubmissionRequest, submit};

use crate::{
    app::{App, AppState},
    error::{AppError, Result},
    qobuz::{
        Credentials, QobuzError,
        explore::{EXPLORE_PAGE_SIZE, ExploreCategory, ExploreItem, ExploreItemKind},
        search::Row,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const FEED_TTL: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_ALBUM_TRACKS: usize = 500;
const MAX_PLAYLIST_TRACKS: usize = 1_000;
const MAX_EMPTY_PAGE_SKIPS: usize = 2;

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
    pub fn clear(&mut self) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.feeds.clear();
        self.details.clear();
        self.artwork.clear();
        self.detail_artwork.clear();
    }

    fn start(&mut self, sequence: u64) -> Result<CancellationToken> {
        if sequence <= self.sequence {
            return Err(stale());
        }
        self.sequence = sequence;
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        Ok(self.cancel.clone())
    }

    fn check(&self, sequence: u64) -> Result<()> {
        (sequence == self.sequence && !self.cancel.is_cancelled()).then_some(()).ok_or_else(stale)
    }

    fn record_artwork(&mut self, item: &ExploreItem) {
        if let Some(url) = &item.artwork {
            self.artwork.insert((item.kind, item.id.clone()), url.clone());
        }
        if let Some(url) = &item.detail_artwork {
            self.detail_artwork.insert((item.kind, item.id.clone()), url.clone());
        }
    }

    fn cached_feed(&mut self, cat: ExploreCategory, genres: &[u32], now: Instant) -> Option<ExploreFeed> {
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

    fn store_feed(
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
            CachedEntry { value: CachedFeed { items, total, next_offset, has_more }, fetched_at: now },
        );
    }

    fn append_feed(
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
            let mut seen: HashSet<(ExploreItemKind, String)> =
                entry.value.items.iter().map(|i| (i.kind, i.id.clone())).collect();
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
                    value: CachedFeed { items: page_items.to_vec(), total, next_offset, has_more },
                    fetched_at: now,
                },
            );
        }
    }

    fn cached_detail(&mut self, kind: ExploreItemKind, id: &str, now: Instant) -> Option<ExploreDetail> {
        let key = (kind, id.to_owned());
        let entry = self.details.get(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.details.remove(&key);
            return None;
        }
        Some(entry.value.clone())
    }

    fn store_detail(&mut self, detail: ExploreDetail, now: Instant) {
        self.record_artwork(&detail.item);
        self.details.insert(
            (detail.item.kind, detail.item.id.clone()),
            CachedEntry { value: detail, fetched_at: now },
        );
    }

    fn find_item(&self, kind: ExploreItemKind, id: &str) -> Option<&ExploreItem> {
        self.details
            .get(&(kind, id.to_owned()))
            .map(|e| &e.value.item)
            .or_else(|| self.feeds.values().flat_map(|f| f.value.items.iter()).find(|i| i.kind == kind && i.id == id))
    }

    fn artwork_url(&self, kind: ExploreItemKind, id: &str, hires: bool) -> Option<String> {
        if hires {
            self.detail_artwork
                .get(&(kind, id.to_owned()))
                .cloned()
                .or_else(|| self.find_item(kind, id).and_then(|i| i.detail_artwork.clone()))
                .or_else(|| self.artwork_url(kind, id, false))
        } else {
            self.artwork
                .get(&(kind, id.to_owned()))
                .cloned()
                .or_else(|| self.find_item(kind, id).and_then(|i| i.artwork.clone()))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreFeedRequest {
    pub sequence: u64,
    pub category: ExploreCategory,
    #[serde(default)]
    pub genres: Vec<u32>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreFeed {
    pub category: ExploreCategory,
    pub genres: Vec<u32>,
    pub items: Vec<ExploreItem>,
    pub total: Option<usize>,
    pub next_offset: usize,
    pub has_more: bool,
    pub cached: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreDetailRequest {
    pub sequence: u64,
    pub kind: ExploreItemKind,
    pub id: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreDetail {
    pub item: ExploreItem,
    pub tracks: Vec<Row>,
    pub total: Option<usize>,
}

fn stale() -> AppError {
    AppError::new("explore_cancelled", "explore", "This explore request was superseded.", false)
}

fn require_account(state: &AppState) -> Result<Credentials> {
    state.account.clone().ok_or_else(|| {
        AppError::new("explore_account", "explore", "Connect your Qobuz account to browse featured releases and playlists.", false)
    })
}

async fn with_timeout<T>(fut: impl Future<Output = std::result::Result<T, QobuzError>>, msg: &'static str) -> Result<T> {
    tokio::time::timeout(REQUEST_TIMEOUT, fut)
        .await
        .map_err(|_| AppError::new("explore_timeout", "explore", msg, true))?
        .map_err(|e| AppError::new(e.code, "explore", e.message, e.retryable))
}

fn canonical_genres(mut genres: Vec<u32>) -> Result<Vec<u32>> {
    let all = crate::search::genres();
    if genres.len() > all.len() {
        return Err(AppError::invalid("explore", "The genre filter is too large."));
    }
    genres.sort_unstable();
    genres.dedup();
    if genres.iter().any(|id| !all.iter().any(|g| g.id == *id)) {
        return Err(AppError::invalid("explore", "An unknown genre was selected."));
    }
    Ok(genres)
}

fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn compute_has_more(next_offset: usize, raw_count: usize, total: Option<usize>) -> bool {
    if raw_count == 0 {
        false
    } else if let Some(total) = total {
        next_offset < total
    } else {
        raw_count >= EXPLORE_PAGE_SIZE
    }
}

async fn fetch_feed_batch(
    app: &App,
    category: ExploreCategory,
    genres: &[u32],
    start_offset: usize,
    account: &Credentials,
) -> Result<(Vec<ExploreItem>, Option<usize>, usize, bool)> {
    let mut offset = start_offset;
    for _ in 0..=MAX_EMPTY_PAGE_SKIPS {
        let page = with_timeout(
            app.qobuz.fetch_explore_page(category, genres, offset, account),
            "Explore request timed out. Try again.",
        )
        .await?;
        let next_offset = offset.saturating_add(page.raw_count);
        let has_more = compute_has_more(next_offset, page.raw_count, page.total);
        if !page.items.is_empty() || !has_more {
            return Ok((page.items, page.total, next_offset, has_more));
        }
        offset = next_offset;
    }
    Ok((Vec::new(), None, offset, false))
}

pub async fn feed(app: &App, request: ExploreFeedRequest) -> Result<ExploreFeed> {
    let genres = canonical_genres(request.genres)?;
    let (stop, account) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        if request.offset == 0
            && !request.refresh
            && let Some(cached) = state.explore.cached_feed(request.category, &genres, Instant::now())
        {
            return Ok(cached);
        }
        (stop, account)
    };
    let (items, total, next_offset, has_more) = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(stale()),
        res = fetch_feed_batch(app, request.category, &genres, request.offset, &account) => res?,
    };
    let mut state = app.state();
    state.explore.check(request.sequence)?;
    if request.offset == 0 {
        state.explore.store_feed(
            request.category,
            genres.clone(),
            items.clone(),
            total,
            next_offset,
            has_more,
            Instant::now(),
        );
    } else {
        state.explore.append_feed(
            request.category,
            genres.clone(),
            &items,
            total,
            next_offset,
            has_more,
            Instant::now(),
        );
    }
    Ok(ExploreFeed {
        category: request.category,
        genres,
        items,
        total,
        next_offset,
        has_more,
        cached: false,
    })
}

pub async fn detail(app: &App, request: ExploreDetailRequest) -> Result<ExploreDetail> {
    if !valid_item_id(&request.id) {
        return Err(AppError::invalid("explore", "Invalid catalog item ID."));
    }
    let (stop, account, cached_item) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        if let Some(cached) = state.explore.cached_detail(request.kind, &request.id, Instant::now()) {
            return Ok(cached);
        }
        (stop, account, state.explore.find_item(request.kind, &request.id).cloned())
    };
    let fetched = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(stale()),
        res = fetch_detail_uncancelled(app, request.kind, &request.id, &account, cached_item) => res?,
    };
    let mut state = app.state();
    state.explore.check(request.sequence)?;
    state.explore.store_detail(fetched.clone(), Instant::now());
    Ok(fetched)
}

fn extend_unique_tracks(tracks: &mut Vec<Row>, seen: &mut HashSet<String>, batch: Vec<Row>) -> usize {
    let mut added = 0;
    for row in batch {
        if seen.insert(row.key.id.clone()) {
            tracks.push(row);
            added += 1;
        }
    }
    added
}

async fn fetch_detail_uncancelled(
    app: &App,
    kind: ExploreItemKind,
    id: &str,
    account: &Credentials,
    cached: Option<ExploreItem>,
) -> Result<ExploreDetail> {
    match kind {
        ExploreItemKind::Playlist => {
            let (mut item, first_tracks, total, first_raw) =
                with_timeout(app.qobuz.fetch_playlist_detail(id, 0, account), "Playlist lookup timed out.").await?;
            let mut seen = HashSet::new();
            let mut tracks = Vec::new();
            extend_unique_tracks(&mut tracks, &mut seen, first_tracks);
            let mut raw_offset = first_raw;
            while first_raw > 0 && total.is_some_and(|t| raw_offset < t) && tracks.len() < MAX_PLAYLIST_TRACKS {
                let (_, more, _, raw_count) =
                    with_timeout(app.qobuz.fetch_playlist_detail(id, raw_offset, account), "Playlist lookup timed out.").await?;
                if raw_count == 0 || extend_unique_tracks(&mut tracks, &mut seen, more) == 0 {
                    break;
                }
                raw_offset += raw_count;
            }
            if item.artwork.is_none() { item.artwork = cached.as_ref().and_then(|c| c.artwork.clone()); }
            if item.detail_artwork.is_none() { item.detail_artwork = cached.and_then(|c| c.detail_artwork); }
            Ok(ExploreDetail { item, tracks, total })
        }
        ExploreItemKind::Album => {
            let (mut item, first_tracks, total, first_raw) =
                with_timeout(app.qobuz.fetch_album_detail(id, 0, account), "Release lookup timed out.").await?;
            let mut seen = HashSet::new();
            let mut tracks = Vec::new();
            extend_unique_tracks(&mut tracks, &mut seen, first_tracks);
            let mut raw_offset = first_raw;
            while first_raw > 0 && total.is_some_and(|t| raw_offset < t) && tracks.len() < MAX_ALBUM_TRACKS {
                let (_, more, _, raw_count) =
                    with_timeout(app.qobuz.fetch_album_detail(id, raw_offset, account), "Release lookup timed out.").await?;
                if raw_count == 0 || extend_unique_tracks(&mut tracks, &mut seen, more) == 0 {
                    break;
                }
                raw_offset += raw_count;
            }
            if item.award.is_none() { item.award = cached.as_ref().and_then(|c| c.award.clone()); }
            if item.genre.is_none() { item.genre = cached.as_ref().and_then(|c| c.genre.clone()); }
            if item.description.is_none() { item.description = cached.as_ref().and_then(|c| c.description.clone()); }
            if item.artwork.is_none() { item.artwork = cached.as_ref().and_then(|c| c.artwork.clone()); }
            if item.detail_artwork.is_none() { item.detail_artwork = cached.and_then(|c| c.detail_artwork); }
            Ok(ExploreDetail { item, tracks, total })
        }
    }
}

pub async fn artwork(app: &App, kind: ExploreItemKind, id: String, hires: bool) -> Result<Option<String>> {
    let (url, cancel) = {
        let state = app.state();
        state.ensure_open()?;
        (state.explore.artwork_url(kind, &id, hires), state.account_cancel.clone())
    };
    let Some(url) = url else { return Ok(None) };
    let image = tokio::select! {
        _ = cancel.cancelled() => return Err(stale()),
        image = async {
            if hires { app.media.hires_thumbnail(&url).await } else { app.media.thumbnail(&url).await }
        } => image,
    };
    Ok(image.map(|v| v.as_ref().to_owned()))
}
