mod cache;
mod prefetch;
mod session;
mod submit;

pub(crate) use cache::{clear_feeds as clear_cached_feeds, migrate as migrate_cache};
pub(crate) use prefetch::spawn_prefetch;
pub use session::ExploreSession;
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
    collections::HashSet,
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

const FEED_TTL: Duration = Duration::from_secs(600);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_ALBUM_TRACKS: usize = 500;
const MAX_PLAYLIST_TRACKS: usize = 1_000;
const MAX_EMPTY_PAGE_SKIPS: usize = 2;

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
    AppError::new(
        "explore_cancelled",
        "explore",
        "This explore request was superseded.",
        false,
    )
}

fn require_account(state: &AppState) -> Result<Credentials> {
    state.account.clone().ok_or_else(|| {
        AppError::new(
            "explore_account",
            "explore",
            "Connect your Qobuz account to browse featured releases and playlists.",
            false,
        )
    })
}

async fn with_timeout<T>(
    fut: impl Future<Output = std::result::Result<T, QobuzError>>,
    msg: &'static str,
) -> Result<T> {
    tokio::time::timeout(REQUEST_TIMEOUT, fut)
        .await
        .map_err(|_| AppError::new("explore_timeout", "explore", msg, true))?
        .map_err(|e| AppError::new(e.code, "explore", e.message, e.retryable))
}

fn canonical_genres(mut genres: Vec<u32>) -> Result<Vec<u32>> {
    let all = crate::search::genres();
    if genres.len() > all.len() {
        return Err(AppError::invalid(
            "explore",
            "The genre filter is too large.",
        ));
    }
    genres.sort_unstable();
    genres.dedup();
    if genres.iter().any(|id| !all.iter().any(|g| g.id == *id)) {
        return Err(AppError::invalid(
            "explore",
            "An unknown genre was selected.",
        ));
    }
    Ok(genres)
}

fn valid_item_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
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
            app.qobuz
                .fetch_explore_page(category, genres, offset, account),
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

pub async fn empty_categories(app: &App, genres: Vec<u32>) -> Result<Vec<ExploreCategory>> {
    let genres = canonical_genres(genres)?;
    let (account_fp, mut empty, in_mem_count) = {
        let state = app.state();
        state.ensure_open()?;
        let now = Instant::now();
        let empty = state.explore.known_empty_categories(&genres, now);
        let in_mem = state.explore.fresh_feed_count(&genres, now);
        (state.fingerprint.clone(), empty, in_mem)
    };
    if in_mem_count < prefetch::ALL_CATEGORIES.len()
        && let Some(fp) = account_fp
    {
        let storage = app.storage.clone();
        let g = genres.clone();
        let rows = tokio::task::spawn_blocking(move || {
            cache::load_all_feeds_for_genres(&storage, &fp, &g)
        })
        .await
        .unwrap_or_default();
        if !rows.is_empty() {
            let mut state = app.state();
            let now = Instant::now();
            for rec in rows {
                state.explore.hydrate_feed(
                    rec.category,
                    rec.genres,
                    rec.items,
                    rec.total,
                    rec.next_offset,
                    rec.has_more,
                    now,
                );
            }
            empty = state.explore.known_empty_categories(&genres, now);
        }
    }
    Ok(empty)
}

pub async fn feed(app: &Arc<App>, request: ExploreFeedRequest) -> Result<ExploreFeed> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let genres = canonical_genres(request.genres.clone())?;
    let (stop, account, account_fp, epoch, acct_cancel) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        if request.offset == 0
            && !request.refresh
            && let Some(cached) =
                state
                    .explore
                    .cached_feed(request.category, &genres, Instant::now())
        {
            return Ok(cached);
        }
        (
            stop,
            account,
            state.fingerprint.clone(),
            state.account_epoch,
            state.account_cancel.clone(),
        )
    };
    if request.offset == 0
        && !request.refresh
        && let Some(fp) = account_fp.clone()
    {
        let storage = app.storage.clone();
        let g = genres.clone();
        let cat = request.category;
        let db_hit = tokio::task::spawn_blocking(move || cache::load_feed(&storage, &fp, cat, &g))
            .await
            .ok()
            .flatten();
        if let Some(rec) = db_hit {
            let mut state = app.state();
            if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
                return Err(stale());
            }
            state.explore.check(request.sequence)?;
            let targets: Vec<(String, bool)> = rec
                .items
                .iter()
                .filter_map(|i| {
                    let is_pl = i.kind == ExploreItemKind::Playlist;
                    let url = if is_pl {
                        i.detail_artwork.as_ref().or(i.artwork.as_ref())
                    } else {
                        i.artwork.as_ref()
                    }?;
                    Some((url.clone(), is_pl))
                })
                .collect();
            state.explore.store_feed(
                rec.category,
                rec.genres.clone(),
                rec.items.clone(),
                rec.total,
                rec.next_offset,
                rec.has_more,
                Instant::now(),
            );
            drop(state);
            prefetch::spawn_artwork_prefetch(app.clone(), targets, epoch, acct_cancel);
            return Ok(ExploreFeed {
                category: rec.category,
                genres: rec.genres,
                items: rec.items,
                total: rec.total,
                next_offset: rec.next_offset,
                has_more: rec.has_more,
                cached: true,
            });
        }
    }
    fetch_network_feed(
        app,
        request,
        genres,
        FeedWork {
            stop,
            account,
            account_fp,
            epoch,
            acct_cancel,
            admission,
        },
    )
    .await
}

struct FeedWork {
    stop: tokio_util::sync::CancellationToken,
    account: Credentials,
    account_fp: Option<String>,
    epoch: u64,
    acct_cancel: tokio_util::sync::CancellationToken,
    admission: crate::lifecycle::Admission,
}

async fn fetch_network_feed(
    app: &Arc<App>,
    request: ExploreFeedRequest,
    genres: Vec<u32>,
    work: FeedWork,
) -> Result<ExploreFeed> {
    let FeedWork {
        stop,
        account,
        account_fp,
        epoch,
        acct_cancel,
        admission,
    } = work;
    let (items, total, next_offset, has_more) = tokio::select! {
        biased;
        _ = admission.cancel.cancelled() => return Err(stale()),
        _ = stop.cancelled() => return Err(stale()),
        res = fetch_feed_batch(app, request.category, &genres, request.offset, &account) => res?,
    };
    let targets: Vec<(String, bool)> = items
        .iter()
        .filter_map(|i| {
            let is_pl = i.kind == ExploreItemKind::Playlist;
            let url = if is_pl {
                i.detail_artwork.as_ref().or(i.artwork.as_ref())
            } else {
                i.artwork.as_ref()
            }?;
            Some((url.clone(), is_pl))
        })
        .collect();
    let db_record = {
        let mut state = app.state();
        if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
            return Err(stale());
        }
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
        state.explore.feed_record(request.category, &genres)
    };
    if let (Some(fp), Some(record)) = (account_fp, db_record) {
        let storage = app.storage.clone();
        let _ = tokio::task::spawn_blocking(move || cache::save_feed(&storage, &fp, &record)).await;
    }
    if !targets.is_empty() {
        prefetch::spawn_artwork_prefetch(app.clone(), targets, epoch, acct_cancel);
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
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    if !valid_item_id(&request.id) {
        return Err(AppError::invalid("explore", "Invalid catalog item ID."));
    }
    let (stop, account, cached_item) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        if let Some(cached) = state
            .explore
            .cached_detail(request.kind, &request.id, Instant::now())
        {
            return Ok(cached);
        }
        (
            stop,
            account,
            state.explore.find_item(request.kind, &request.id).cloned(),
        )
    };
    let fetched = tokio::select! {
        biased;
        _ = admission.cancel.cancelled() => return Err(stale()),
        _ = stop.cancelled() => return Err(stale()),
        res = fetch_detail_uncancelled(app, request.kind, &request.id, &account, cached_item) => res?,
    };
    let mut state = app.state();
    if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
        return Err(stale());
    }
    state.explore.check(request.sequence)?;
    state.explore.store_detail(fetched.clone(), Instant::now());
    Ok(fetched)
}

fn extend_unique_tracks(
    tracks: &mut Vec<Row>,
    seen: &mut HashSet<String>,
    batch: Vec<Row>,
) -> usize {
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
            let (mut item, first_tracks, total, first_raw) = with_timeout(
                app.qobuz.fetch_playlist_detail(id, 0, account),
                "Playlist lookup timed out.",
            )
            .await?;
            let mut seen = HashSet::new();
            let mut tracks = Vec::new();
            extend_unique_tracks(&mut tracks, &mut seen, first_tracks);
            let mut raw_offset = first_raw;
            while first_raw > 0
                && total.is_some_and(|t| raw_offset < t)
                && tracks.len() < MAX_PLAYLIST_TRACKS
            {
                let (_, more, _, raw_count) = with_timeout(
                    app.qobuz.fetch_playlist_detail(id, raw_offset, account),
                    "Playlist lookup timed out.",
                )
                .await?;
                if raw_count == 0 || extend_unique_tracks(&mut tracks, &mut seen, more) == 0 {
                    break;
                }
                raw_offset += raw_count;
            }
            if item.artwork.is_none() {
                item.artwork = cached.as_ref().and_then(|c| c.artwork.clone());
            }
            if item.detail_artwork.is_none() {
                item.detail_artwork = cached.and_then(|c| c.detail_artwork);
            }
            Ok(ExploreDetail {
                item,
                tracks,
                total,
            })
        }
        ExploreItemKind::Album => {
            let (mut item, first_tracks, total, first_raw) = with_timeout(
                app.qobuz.fetch_album_detail(id, 0, account),
                "Release lookup timed out.",
            )
            .await?;
            let mut seen = HashSet::new();
            let mut tracks = Vec::new();
            extend_unique_tracks(&mut tracks, &mut seen, first_tracks);
            let mut raw_offset = first_raw;
            while first_raw > 0
                && total.is_some_and(|t| raw_offset < t)
                && tracks.len() < MAX_ALBUM_TRACKS
            {
                let (_, more, _, raw_count) = with_timeout(
                    app.qobuz.fetch_album_detail(id, raw_offset, account),
                    "Release lookup timed out.",
                )
                .await?;
                if raw_count == 0 || extend_unique_tracks(&mut tracks, &mut seen, more) == 0 {
                    break;
                }
                raw_offset += raw_count;
            }
            if item.award.is_none() {
                item.award = cached.as_ref().and_then(|c| c.award.clone());
            }
            if item.genre.is_none() {
                item.genre = cached.as_ref().and_then(|c| c.genre.clone());
            }
            if item.description.is_none() {
                item.description = cached.as_ref().and_then(|c| c.description.clone());
            }
            if item.artwork.is_none() {
                item.artwork = cached.as_ref().and_then(|c| c.artwork.clone());
            }
            if item.detail_artwork.is_none() {
                item.detail_artwork = cached.and_then(|c| c.detail_artwork);
            }
            Ok(ExploreDetail {
                item,
                tracks,
                total,
            })
        }
    }
}

pub async fn artwork(
    app: &App,
    kind: ExploreItemKind,
    id: String,
    hires: bool,
) -> Result<Option<String>> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let effective_hires = hires || kind == ExploreItemKind::Playlist;
    let (url, cancel) = {
        let state = app.state();
        state.ensure_open()?;
        (
            state.explore.artwork_url(kind, &id, effective_hires),
            state.account_cancel.clone(),
        )
    };
    let Some(url) = url else { return Ok(None) };
    if let Some(hit) = app.media.cached_thumbnail(&url, effective_hires) {
        return Ok(hit.map(|v| v.as_ref().to_owned()));
    }
    let storage = app.storage.clone();
    let lookup_url = url.clone();
    let db_hit = tokio::task::spawn_blocking(move || {
        cache::load_artwork(&storage, &lookup_url, effective_hires)
    })
    .await
    .ok()
    .flatten();
    if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
        return Err(stale());
    }
    if let Some(data_uri) = db_hit {
        app.media
            .seed_thumbnail(&url, effective_hires, Arc::from(data_uri.as_str()));
        return Ok(Some(data_uri));
    }
    let image = tokio::select! {
        _ = admission.cancel.cancelled() => return Err(stale()),
        _ = cancel.cancelled() => return Err(stale()),
        image = async {
            if effective_hires { app.media.hires_thumbnail(&url).await } else { app.media.thumbnail(&url).await }
        } => image,
    };
    if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
        return Err(stale());
    }
    if let Some(data) = &image {
        let storage = app.storage.clone();
        let save_url = url;
        let save_data = data.as_ref().to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            cache::save_artwork(&storage, &save_url, effective_hires, &save_data)
        })
        .await;
    }
    Ok(image.map(|v| v.as_ref().to_owned()))
}

#[cfg(test)]
mod tests;
