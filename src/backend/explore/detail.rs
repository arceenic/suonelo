use super::{App, Credentials, ExploreItem, require_account, stale, valid_item_id, with_timeout};
use crate::{
    error::{AppError, Result},
    qobuz::{explore::ExploreItemKind, search::Row},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, time::Instant};

const MAX_ALBUM_TRACKS: usize = 500;
const MAX_PLAYLIST_TRACKS: usize = 1_000;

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

pub fn close_detail(app: &App, sequence: u64, epoch: u64) -> Result<()> {
    let mut state = app.state();
    state.ensure_open()?;
    if state.account_epoch != epoch {
        return Err(stale());
    }
    state.explore.start(sequence)?;
    state.explore.close_detail();
    Ok(())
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

async fn fetch_detail_page(
    app: &App,
    kind: ExploreItemKind,
    id: &str,
    offset: usize,
    account: &Credentials,
) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize)> {
    match kind {
        ExploreItemKind::Playlist => {
            with_timeout(
                app.qobuz.fetch_playlist_detail(id, offset, account),
                "Playlist lookup timed out.",
            )
            .await
        }
        ExploreItemKind::Album => {
            with_timeout(
                app.qobuz.fetch_album_detail(id, offset, account),
                "Release lookup timed out.",
            )
            .await
        }
    }
}

fn merge_cached_metadata(
    item: &mut ExploreItem,
    kind: ExploreItemKind,
    cached: Option<ExploreItem>,
) {
    let Some(cached) = cached else {
        return;
    };
    if kind == ExploreItemKind::Album {
        if item.award.is_none() {
            item.award = cached.award;
        }
        if item.genre.is_none() {
            item.genre = cached.genre;
        }
        if item.description.is_none() {
            item.description = cached.description;
        }
    }
    if item.artwork.is_none() {
        item.artwork = cached.artwork;
    }
    if item.detail_artwork.is_none() {
        item.detail_artwork = cached.detail_artwork;
    }
}

async fn fetch_detail_uncancelled(
    app: &App,
    kind: ExploreItemKind,
    id: &str,
    account: &Credentials,
    cached: Option<ExploreItem>,
) -> Result<ExploreDetail> {
    let max_tracks = match kind {
        ExploreItemKind::Playlist => MAX_PLAYLIST_TRACKS,
        ExploreItemKind::Album => MAX_ALBUM_TRACKS,
    };
    let (mut item, first_tracks, total, first_raw) =
        fetch_detail_page(app, kind, id, 0, account).await?;
    let mut seen = HashSet::new();
    let mut tracks = Vec::new();
    extend_unique_tracks(&mut tracks, &mut seen, first_tracks);
    let mut raw_offset = first_raw;
    while first_raw > 0 && total.is_some_and(|t| raw_offset < t) && tracks.len() < max_tracks {
        let (_, more, _, raw_count) = fetch_detail_page(app, kind, id, raw_offset, account).await?;
        if raw_count == 0 || extend_unique_tracks(&mut tracks, &mut seen, more) == 0 {
            break;
        }
        raw_offset += raw_count;
    }
    merge_cached_metadata(&mut item, kind, cached);
    Ok(ExploreDetail {
        item,
        tracks,
        total,
    })
}
