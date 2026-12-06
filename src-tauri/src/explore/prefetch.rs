use super::{
    cache::{self, CachedFeedRecord},
    fetch_feed_batch,
};
use crate::{
    app::{App, AppState},
    qobuz::{
        Credentials,
        explore::{ExploreCategory, ExploreItemKind},
    },
};
use futures_util::stream::{self, StreamExt};
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;

pub(super) const ALL_CATEGORIES: [ExploreCategory; 5] = [
    ExploreCategory::NewReleases,
    ExploreCategory::Playlists,
    ExploreCategory::Essentials,
    ExploreCategory::TopAlbums,
    ExploreCategory::Awards,
];

const FEED_PREFETCH_CONCURRENCY: usize = 5;
const ARTWORK_PREFETCH_CONCURRENCY: usize = 4;

pub(crate) fn spawn_prefetch(app: Arc<App>, state: &AppState) {
    if app.handle.get().is_none()
        || state.closing
        || app.lifecycle.speculative_admission().is_none()
    {
        return;
    }
    let Some(account) = state.account.clone() else {
        return;
    };
    let Some(account_fp) = state.fingerprint.clone() else {
        return;
    };
    let epoch = state.account_epoch;
    let cancel = state.account_cancel.clone();
    let tracker = app.tasks.clone();
    tracker.spawn(async move {
        run_prefetch(app, account, account_fp, epoch, cancel).await;
    });
}

pub(super) fn spawn_artwork_prefetch(
    app: Arc<App>,
    targets: Vec<(String, bool)>,
    epoch: u64,
    cancel: CancellationToken,
) {
    if app.handle.get().is_none()
        || targets.is_empty()
        || app.lifecycle.speculative_admission().is_none()
    {
        return;
    }
    let tracker = app.tasks.clone();
    tracker.spawn(async move {
        prefetch_artwork_urls(app, targets, epoch, cancel).await;
    });
}

async fn run_prefetch(
    app: Arc<App>,
    account: Credentials,
    account_fp: String,
    epoch: u64,
    cancel: CancellationToken,
) {
    let Some(admission) = app.lifecycle.speculative_admission() else {
        return;
    };
    let cycle = admission.cycle;
    let Some((present, mut artwork_targets)) =
        hydrate_prefetch(&app, &account_fp, epoch, &admission).await
    else {
        return;
    };
    // Phase 2: Concurrently fetch missing/stale root feeds from Qobuz and persist to SQLite.
    let missing: Vec<ExploreCategory> = ALL_CATEGORIES
        .into_iter()
        .filter(|cat| !present.contains(cat))
        .collect();

    if !missing.is_empty() {
        let fetched_urls = Arc::new(std::sync::Mutex::new(
            Vec::<(usize, Vec<(String, bool)>)>::new(),
        ));
        let results_urls = fetched_urls.clone();
        stream::iter(missing.into_iter().enumerate())
            .for_each_concurrent(FEED_PREFETCH_CONCURRENCY, |(idx, category)| {
                let app = app.clone();
                let account = account.clone();
                let account_fp = account_fp.clone();
                let cancel = cancel.clone();
                let admission = admission.clone();
                let results_urls = results_urls.clone();
                async move {
                    if cancel.is_cancelled() || app.stop.is_cancelled() {
                        return;
                    }
                    let fetched = tokio::select! {
                        biased;
                        _ = admission.cancel.cancelled() => return,
                        _ = cancel.cancelled() => return,
                        _ = app.stop.cancelled() => return,
                        res = fetch_feed_batch(&app, category, &[], 0, &account) => res,
                    };
                    let Ok((items, total, next_offset, has_more)) = fetched else {
                        return;
                    };
                    let urls = item_artwork_targets(&items);
                    let record = CachedFeedRecord {
                        category,
                        genres: Vec::new(),
                        items: items.clone(),
                        total,
                        next_offset,
                        has_more,
                    };
                    {
                        let mut state = app.state();
                        if state.account_epoch != epoch
                            || state.closing
                            || !app.lifecycle.current(cycle)
                            || admission.cancel.is_cancelled()
                        {
                            return;
                        }
                        state.explore.hydrate_feed(
                            category,
                            Vec::new(),
                            items,
                            total,
                            next_offset,
                            has_more,
                            Instant::now(),
                        );
                    }
                    let storage = app.storage.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        cache::save_feed(&storage, &account_fp, &record);
                    })
                    .await;
                    if let Ok(mut guard) = results_urls.lock() {
                        guard.push((idx, urls));
                    }
                    emit_explore_updated(&app);
                }
            })
            .await;

        artwork_targets.extend(collected_artwork(&fetched_urls));
    }

    // Phase 3: Silently prefetch card cover art concurrently into memory + SQLite.
    prefetch_artwork_urls(app, artwork_targets, epoch, cancel).await;
}

async fn prefetch_artwork_urls(
    app: Arc<App>,
    raw_targets: Vec<(String, bool)>,
    epoch: u64,
    cancel: CancellationToken,
) {
    let Some(admission) = app.lifecycle.speculative_admission() else {
        return;
    };
    let cycle = admission.cycle;
    if raw_targets.is_empty() || cancel.is_cancelled() || app.stop.is_cancelled() {
        return;
    }
    let mut seen = HashSet::new();
    let unique: Vec<(String, bool)> = raw_targets
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect();
    let storage = app.storage.clone();
    let check_targets = unique.clone();
    let cached_hashes = tokio::task::spawn_blocking(move || {
        cache::existing_artwork_hashes(&storage, &check_targets)
    })
    .await
    .unwrap_or_default();

    let to_fetch: Vec<(String, bool)> = unique
        .into_iter()
        .filter(|(url, hires)| {
            !cached_hashes.contains(&cache::artwork_hash(url, *hires))
                && app.media.cached_thumbnail(url, *hires).is_none()
        })
        .collect();

    if to_fetch.is_empty() {
        return;
    }

    stream::iter(to_fetch)
        .for_each_concurrent(ARTWORK_PREFETCH_CONCURRENCY, |(url, hires)| {
            let app = app.clone();
            let cancel = cancel.clone();
                let admission = admission.clone();
            async move {
                if cancel.is_cancelled() || app.stop.is_cancelled() {
                    return;
                }
                if app.state().account_epoch != epoch {
                    return;
                }
                if app.state().queue.active() {
                    tokio::select! {
                        biased;
                        _ = admission.cancel.cancelled() => return,
                        _ = cancel.cancelled() => return,
                        _ = app.stop.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_millis(180)) => {}
                    }
                }
                let image = tokio::select! {
                    biased;
                    _ = admission.cancel.cancelled() => return,
                        _ = cancel.cancelled() => return,
                    _ = app.stop.cancelled() => return,
                    img = async {
                        if hires { app.media.hires_thumbnail(&url).await } else { app.media.thumbnail(&url).await }
                    } => img,
                };
                if admission.cancel.is_cancelled() || !app.lifecycle.current(cycle) || app.state().account_epoch != epoch { return; }
                if let Some(data_uri) = image {
                    let storage = app.storage.clone();
                    let data = data_uri.as_ref().to_owned();
                    let _ = tokio::task::spawn_blocking(move || {
                        cache::save_artwork(&storage, &url, hires, &data);
                    })
                    .await;
                }
            }
        })
        .await;
}

fn emit_explore_updated(app: &App) {
    if let Some(handle) = app.handle.get() {
        let _ = handle.emit("explore-updated", ());
    }
}

async fn hydrate_prefetch(
    app: &Arc<App>,
    account_fp: &str,
    epoch: u64,
    admission: &crate::lifecycle::Admission,
) -> Option<(HashSet<ExploreCategory>, Vec<(String, bool)>)> {
    // Phase 1: Hydrate fresh root feeds immediately from SQLite cache.
    let storage = app.storage.clone();
    let fp_clone = account_fp.to_owned();
    let hydrated = tokio::task::spawn_blocking(move || {
        cache::load_all_feeds_for_genres(&storage, &fp_clone, &[])
    })
    .await
    .unwrap_or_default();

    let mut present = HashSet::new();
    let mut artwork_targets: Vec<(String, bool)> = Vec::new();
    if !hydrated.is_empty() {
        let mut state = app.state();
        if state.account_epoch != epoch
            || state.closing
            || !app.lifecycle.current(admission.cycle)
            || admission.cancel.is_cancelled()
        {
            return None;
        }
        let now = Instant::now();
        for record in hydrated {
            present.insert(record.category);
            for item in &record.items {
                let is_pl = item.kind == ExploreItemKind::Playlist;
                let url = if is_pl {
                    item.detail_artwork.as_ref().or(item.artwork.as_ref())
                } else {
                    item.artwork.as_ref()
                };
                if let Some(url) = url {
                    artwork_targets.push((url.clone(), is_pl));
                }
            }
            state.explore.hydrate_feed(
                record.category,
                record.genres,
                record.items,
                record.total,
                record.next_offset,
                record.has_more,
                now,
            );
        }
        drop(state);
        emit_explore_updated(app);
    }

    Some((present, artwork_targets))
}

type ArtworkBatches = Vec<(usize, Vec<(String, bool)>)>;

fn collected_artwork(fetched_urls: &std::sync::Mutex<ArtworkBatches>) -> Vec<(String, bool)> {
    let mut artwork_targets = Vec::new();
    if let Ok(mut batches) = fetched_urls.lock() {
        batches.sort_by_key(|(idx, _)| *idx);
        for (_, urls) in batches.drain(..) {
            artwork_targets.extend(urls);
        }
    }
    artwork_targets
}

pub(super) fn item_artwork_targets(
    items: &[crate::qobuz::explore::ExploreItem],
) -> Vec<(String, bool)> {
    items
        .iter()
        .filter_map(|item| {
            let playlist = item.kind == ExploreItemKind::Playlist;
            let url = if playlist {
                item.detail_artwork.as_ref().or(item.artwork.as_ref())
            } else {
                item.artwork.as_ref()
            }?;
            Some((url.clone(), playlist))
        })
        .collect()
}
