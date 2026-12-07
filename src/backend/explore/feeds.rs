use super::{
    ExploreFeed, ExploreFeedRequest, cache, canonical_genres, fetch_feed_batch, prefetch,
    require_account, stale,
};
use crate::{app::App, error::Result, qobuz::Credentials};
use std::{sync::Arc, time::Instant};

pub async fn feed(app: &Arc<App>, request: ExploreFeedRequest) -> Result<ExploreFeed> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let genres = canonical_genres(request.genres.clone())?;
    let (stop, account, account_fp, epoch, acct_cancel) = {
        let mut state = app.state();
        state.ensure_open()?;
        let account = require_account(&state)?;
        let stop = state.explore.start(request.sequence)?;
        state.explore.select_feed(request.category, &genres);
        if !request.refresh {
            let now = Instant::now();
            let cached = if request.offset == 0 {
                state.explore.cached_feed(request.category, &genres, now)
            } else {
                state
                    .explore
                    .cached_page(request.category, &genres, request.offset, now)
            };
            if let Some(page) = cached {
                return Ok(page);
            }
        }

        (
            stop,
            account,
            state.fingerprint.clone(),
            state.account_epoch,
            state.account_cancel.clone(),
        )
    };
    let work = FeedWork {
        stop,
        account,
        account_fp,
        epoch,
        acct_cancel,
        admission,
    };
    if let Some(page) = cached_disk_feed(app, &request, &genres, &work).await? {
        return Ok(page);
    }
    if request.offset >= super::session::CACHED_OFFSET {
        return Err(stale());
    }
    fetch_network_feed(app, request, genres, work).await
}

async fn cached_disk_feed(
    app: &Arc<App>,
    request: &ExploreFeedRequest,
    genres: &[u32],
    work: &FeedWork,
) -> Result<Option<ExploreFeed>> {
    if request.refresh || (request.offset != 0 && request.offset < super::session::CACHED_OFFSET) {
        return Ok(None);
    }
    let Some(fp) = work.account_fp.clone() else {
        return Ok(None);
    };
    let storage = app.storage.clone();
    let g = genres.to_vec();
    let cat = request.category;
    let db_hit = tokio::task::spawn_blocking(move || cache::load_feed(&storage, &fp, cat, &g))
        .await
        .ok()
        .flatten();
    let Some(rec) = db_hit else { return Ok(None) };
    let page;
    let targets;
    {
        let mut state = app.state();
        if !app.lifecycle.current(work.admission.cycle) || work.admission.cancel.is_cancelled() {
            return Err(stale());
        }
        state.explore.check(request.sequence)?;
        if state.account_epoch != work.epoch || state.fingerprint != work.account_fp {
            return Err(stale());
        }
        targets = prefetch::item_artwork_targets(&rec.items);
        state.explore.store_feed(
            rec.category,
            rec.genres,
            rec.items,
            rec.total,
            rec.next_offset,
            rec.has_more,
            Instant::now(),
        );
        page = state
            .explore
            .cached_page(request.category, genres, request.offset, Instant::now())
            .ok_or_else(stale)?;
    }
    prefetch::spawn_artwork_prefetch(app.clone(), targets, work.epoch, work.acct_cancel.clone());
    Ok(Some(page))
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
    let targets = prefetch::item_artwork_targets(&items);
    let db_record = {
        let mut state = app.state();
        if !app.lifecycle.current(admission.cycle) || admission.cancel.is_cancelled() {
            return Err(stale());
        }
        state.explore.check(request.sequence)?;
        if state.account_epoch != epoch || state.fingerprint != account_fp {
            return Err(stale());
        }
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
        let page_items = items.clone();
        let replace_pins = request.offset == 0;
        let _ = tokio::task::spawn_blocking(move || {
            cache::save_feed_page(&storage, &fp, &record, &page_items, replace_pins)
        })
        .await;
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

#[cfg(test)]
mod tests;
