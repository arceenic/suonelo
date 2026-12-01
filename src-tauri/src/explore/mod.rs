mod submit;
#[cfg(test)]
mod tests;

pub use submit::{ExploreSubmissionReport, ExploreSubmissionRequest, submit};

use crate::{
    app::{App, AppState},
    error::{AppError, Result},
    qobuz::{
        Credentials, QobuzError,
        explore::{ExploreCategory, ExploreItem, ExploreItemKind},
        search::{Id, Kind, Row},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    future::Future,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const FEED_TTL: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_ALBUM_TRACKS: usize = 500;
const MAX_PLAYLIST_TRACKS: usize = 1_000;

struct CachedEntry<T> {
    value: T,
    fetched_at: Instant,
}

#[derive(Default)]
pub struct ExploreSession {
    sequence: u64,
    cancel: CancellationToken,
    feeds: HashMap<(ExploreCategory, Vec<u32>), CachedEntry<(Vec<ExploreItem>, Option<usize>)>>,
    details: HashMap<(ExploreItemKind, String), CachedEntry<ExploreDetail>>,
    artwork: HashMap<(ExploreItemKind, String), String>,
}

impl ExploreSession {
    pub fn clear(&mut self) {
        self.cancel.cancel();
        self.cancel = CancellationToken::new();
        self.feeds.clear();
        self.details.clear();
        self.artwork.clear();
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

    fn cached_feed(&mut self, cat: ExploreCategory, genres: &[u32], now: Instant) -> Option<ExploreFeed> {
        let key = (cat, genres.to_vec());
        let entry = self.feeds.get(&key)?;
        if now.duration_since(entry.fetched_at) >= FEED_TTL {
            self.feeds.remove(&key);
            return None;
        }
        Some(ExploreFeed {
            category: cat, genres: key.1, items: entry.value.0.clone(), total: entry.value.1, cached: true,
        })
    }

    fn store_feed(&mut self, cat: ExploreCategory, genres: Vec<u32>, items: Vec<ExploreItem>, total: Option<usize>, now: Instant) {
        for item in &items {
            if let Some(url) = &item.artwork {
                self.artwork.insert((item.kind, item.id.clone()), url.clone());
            }
        }
        self.feeds.insert((cat, genres), CachedEntry { value: (items, total), fetched_at: now });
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
        if let Some(url) = &detail.item.artwork {
            self.artwork.insert((detail.item.kind, detail.item.id.clone()), url.clone());
        }
        self.details.insert((detail.item.kind, detail.item.id.clone()), CachedEntry { value: detail, fetched_at: now });
    }

    fn find_item(&self, kind: ExploreItemKind, id: &str) -> Option<&ExploreItem> {
        self.details
            .get(&(kind, id.to_owned()))
            .map(|e| &e.value.item)
            .or_else(|| self.feeds.values().flat_map(|f| f.value.0.iter()).find(|i| i.kind == kind && i.id == id))
    }

    fn artwork_url(&self, kind: ExploreItemKind, id: &str) -> Option<String> {
        self.artwork
            .get(&(kind, id.to_owned()))
            .cloned()
            .or_else(|| self.find_item(kind, id).and_then(|i| i.artwork.clone()))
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
    pub refresh: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreFeed {
    pub category: ExploreCategory,
    pub genres: Vec<u32>,
    pub items: Vec<ExploreItem>,
    pub total: Option<usize>,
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

pub async fn feed(app: &App, request: ExploreFeedRequest) -> Result<ExploreFeed> {
    let genres = canonical_genres(request.genres)?;
    let (stop, account) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        if !request.refresh && let Some(cached) = state.explore.cached_feed(request.category, &genres, Instant::now()) {
            return Ok(cached);
        }
        (stop, account)
    };
    let page = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(stale()),
        res = with_timeout(app.qobuz.fetch_explore_page(request.category, &genres, 0, &account), "Explore request timed out. Try again.") => res?,
    };
    let mut state = app.state();
    state.explore.check(request.sequence)?;
    state.explore.store_feed(request.category, genres.clone(), page.items.clone(), page.total, Instant::now());
    Ok(ExploreFeed { category: request.category, genres, items: page.items, total: page.total, cached: false })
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

async fn fetch_detail_uncancelled(app: &App, kind: ExploreItemKind, id: &str, account: &Credentials, cached: Option<ExploreItem>) -> Result<ExploreDetail> {
    match kind {
        ExploreItemKind::Playlist => {
            let (mut item, mut tracks, total) = with_timeout(app.qobuz.fetch_playlist_detail(id, 0, account), "Playlist lookup timed out.").await?;
            while total.is_some_and(|t| tracks.len() < t) && tracks.len() < MAX_PLAYLIST_TRACKS {
                let (_, more, _) = with_timeout(app.qobuz.fetch_playlist_detail(id, tracks.len(), account), "Playlist lookup timed out.").await?;
                if more.is_empty() { break; }
                tracks.extend(more);
            }
            if item.artwork.is_none() { item.artwork = cached.and_then(|c| c.artwork); }
            Ok(ExploreDetail { item, tracks, total })
        }
        ExploreItemKind::Album => {
            let key = Id { kind: Kind::Album, id: id.to_owned() };
            let (album_row, first_page) = with_timeout(app.qobuz.search_detail(&key, 0, account), "Release lookup timed out.").await?;
            let (mut tracks, total) = (Vec::new(), first_page.as_ref().and_then(|p| p.total));
            if let Some(page) = first_page {
                tracks.extend(page.rows);
                while total.is_some_and(|t| tracks.len() < t) && tracks.len() < MAX_ALBUM_TRACKS {
                    let (_, next) = with_timeout(app.qobuz.search_detail(&key, tracks.len(), account), "Release lookup timed out.").await?;
                    let Some(next) = next.filter(|p| !p.rows.is_empty()) else { break };
                    tracks.extend(next.rows);
                }
            }
            let item = ExploreItem {
                id: album_row.key.id, kind: ExploreItemKind::Album, title: album_row.title, byline: album_row.byline,
                date: album_row.date, edition: album_row.edition, award: cached.as_ref().and_then(|c| c.award.clone()),
                genre_id: album_row.genre_id, genre: cached.as_ref().and_then(|c| c.genre.clone()),
                track_count: album_row.track_count, duration: album_row.duration, bit_depth: album_row.bit_depth,
                sample_rate: album_row.sample_rate, hires: album_row.hires, explicit: album_row.explicit,
                streamable: album_row.streamable, description: cached.as_ref().and_then(|c| c.description.clone()),
                artwork: album_row.artwork.or_else(|| cached.and_then(|c| c.artwork)),
            };
            Ok(ExploreDetail { item, tracks, total })
        }
    }
}

pub async fn artwork(app: &App, kind: ExploreItemKind, id: String) -> Result<Option<String>> {
    let (url, cancel) = {
        let state = app.state();
        state.ensure_open()?;
        (state.explore.artwork_url(kind, &id), state.account_cancel.clone())
    };
    let Some(url) = url else { return Ok(None) };
    let image = tokio::select! {
        _ = cancel.cancelled() => return Err(stale()),
        image = app.media.thumbnail(&url) => image,
    };
    Ok(image.map(|v| v.as_ref().to_owned()))
}
