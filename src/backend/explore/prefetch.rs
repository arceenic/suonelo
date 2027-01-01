use std::{collections::HashSet, sync::Arc, time::Instant};

use futures_util::stream::{self, StreamExt};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;

use super::{
    artwork::{self, Target},
    cache::{self, CachedFeedRecord},
    fetch_feed_batch,
};
use crate::{
    app::{App, AppState},
    qobuz::{Credentials, explore::ExploreCategory},
};

pub(super) const ALL_CATEGORIES: [ExploreCategory; 5] = [
    ExploreCategory::NewReleases,
    ExploreCategory::Playlists,
    ExploreCategory::Essentials,
    ExploreCategory::TopAlbums,
    ExploreCategory::Awards,
];

pub(crate) fn spawn_prefetch(app: Arc<App>, state: &mut AppState) {
    if !state.settings.prefetch_explore
        || app.handle.get().is_none()
        || state.closing
        || app.lifecycle.speculative_admission().is_none()
    {
        return;
    }
    let (Some(account), Some(account_fp)) = (state.account.clone(), state.fingerprint.clone())
    else {
        return;
    };
    let epoch = state.account_epoch;
    let Some(prefetch_cancel) = state.explore.begin_prefetch(epoch, Instant::now()) else {
        return;
    };
    let account_cancel = state.account_cancel.clone();
    let task_app = app.clone();
    app.spawn_task(async move {
        let cancel = account_cancel.child_token();
        let linked = cancel.clone();
        let done = CancellationToken::new();
        let monitor_done = done.clone();
        let watcher = tokio::spawn(async move {
            tokio::select! {
                _ = monitor_done.cancelled() => (),
                _ = prefetch_cancel.cancelled() => linked.cancel(),
            }
        });
        run_prefetch(task_app, account, account_fp, epoch, cancel).await;
        done.cancel();
        let _ = watcher.await;
    });
}

pub(super) fn spawn_artwork_prefetch(
    app: Arc<App>,
    targets: Vec<Target>,
    epoch: u64,
    cancel: CancellationToken,
) {
    if app.handle.get().is_none()
        || targets.is_empty()
        || app.lifecycle.speculative_admission().is_none()
    {
        return;
    }
    let task_app = app.clone();
    app.spawn_task(prefetch_artwork(task_app, targets, epoch, cancel));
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
    let Some((present, mut targets)) = hydrate_prefetch(&app, &account_fp, epoch, &admission).await
    else {
        return;
    };
    let missing: Vec<_> = ALL_CATEGORIES
        .into_iter()
        .filter(|category| !present.contains(category))
        .collect();
    let results = stream::iter(missing)
        .map(|category| {
            fetch_root(
                &app,
                &account,
                &account_fp,
                epoch,
                &cancel,
                &admission,
                category,
            )
        })
        .buffered(5)
        .collect::<Vec<_>>()
        .await;
    let fetched_any = results.iter().any(|items| !items.is_empty());
    for items in results {
        targets.extend(items);
    }
    if fetched_any && !cancel.is_cancelled() {
        emit_explore_updated(&app);
    }
    prefetch_artwork(app, targets, epoch, cancel).await;
}

async fn fetch_root(
    app: &Arc<App>,
    account: &Credentials,
    account_fp: &str,
    epoch: u64,
    cancel: &CancellationToken,
    admission: &crate::lifecycle::Admission,
    category: ExploreCategory,
) -> Vec<Target> {
    let fetched = tokio::select! { biased;
        _ = admission.cancel.cancelled() => return Vec::new(),
        _ = cancel.cancelled() => return Vec::new(),
        _ = app.stop.cancelled() => return Vec::new(),
        result = fetch_feed_batch(app, category, &[], 0, account, Some("prefetch")) => result,
    };
    let Ok((items, total, next_offset, has_more)) = fetched else {
        return Vec::new();
    };
    let targets = artwork::targets(&items);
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
            || !app.lifecycle.current(admission.cycle)
            || admission.cancel.is_cancelled()
        {
            return Vec::new();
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
    let account_fp = account_fp.to_owned();
    let _ =
        tokio::task::spawn_blocking(move || cache::save_feed(&storage, &account_fp, &record)).await;
    targets
}

async fn prefetch_artwork(
    app: Arc<App>,
    targets: Vec<Target>,
    epoch: u64,
    cancel: CancellationToken,
) {
    let targets = artwork::plan_targets(targets);
    stream::iter(targets)
        .for_each_concurrent(4, |target| {
            let app = app.clone();
            let cancel = cancel.clone();
            async move {
                if cancel.is_cancelled() || app.stop.is_cancelled() {
                    return;
                }
                let _ = artwork::ensure(&app, target, epoch, false).await;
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
) -> Option<(HashSet<ExploreCategory>, Vec<Target>)> {
    let storage = app.storage.clone();
    let fp = account_fp.to_owned();
    let records =
        tokio::task::spawn_blocking(move || cache::load_all_feeds_for_genres(&storage, &fp, &[]))
            .await
            .unwrap_or_default();
    let mut present = HashSet::new();
    let mut targets = Vec::new();
    let mut roots = Vec::with_capacity(records.len());
    {
        let mut state = app.state();
        if state.account_epoch != epoch
            || state.closing
            || !app.lifecycle.current(admission.cycle)
            || admission.cancel.is_cancelled()
        {
            return None;
        }
        for record in records {
            present.insert(record.category);
            targets.extend(artwork::targets(&record.items));
            roots.push((record.category, record.items.clone()));
            state.explore.hydrate_feed(
                record.category,
                record.genres,
                record.items,
                record.total,
                record.next_offset,
                record.has_more,
                Instant::now(),
            );
        }
    }
    // Re-establish membership/pins for databases created by older builds, including offline login.
    if !roots.is_empty() {
        let storage = app.storage.clone();
        let fp = account_fp.to_owned();
        let _ =
            tokio::task::spawn_blocking(move || cache::register_roots(&storage, &fp, &roots)).await;
    }
    emit_explore_updated(app);
    Some((present, targets))
}

pub(super) fn item_artwork_targets(items: &[crate::qobuz::explore::ExploreItem]) -> Vec<Target> {
    artwork::targets(items)
}
