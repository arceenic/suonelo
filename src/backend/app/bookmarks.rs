use super::{App, AppState, SubmissionReport};
use crate::{
    error::Result,
    qobuz::{CanonicalResource, Credentials, ResourceKey},
    queue,
};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

impl App {
    pub fn download_bookmarks(self: &Arc<Self>, ids: Option<Vec<u64>>) -> Result<SubmissionReport> {
        let ids = ids.map(|ids| ids.into_iter().collect::<HashSet<_>>());
        let mut state = self.state();
        state.ensure_ready()?;
        let settings = state.settings.clone();
        let mut seen: HashSet<ResourceKey> = HashSet::new();
        let mut report = SubmissionReport::default();
        let mut refresh = Vec::new();
        let requests = state
            .bookmarks
            .values()
            .filter(|bookmark| {
                ids.as_ref()
                    .is_none_or(|ids| ids.contains(&bookmark.dto.id))
            })
            .filter_map(|bookmark| {
                let release_id = if bookmark.key.kind == crate::qobuz::ResourceKind::Album {
                    Some(bookmark.key.id.clone())
                } else {
                    bookmark.release_id.clone()
                };
                if !seen.insert(bookmark.key.clone())
                    || state.queue.is_duplicate_request(
                        &bookmark.key,
                        release_id.as_deref(),
                        &settings,
                    )
                {
                    report.duplicates.push(bookmark.dto.url.clone());
                    return None;
                }
                if bookmark.fingerprint != state.fingerprint || bookmark.dto.reason.is_some() {
                    refresh.push(bookmark.dto.id);
                }
                report.accepted.push(bookmark.dto.url.clone());
                Some(queue::QueueEntryRequest {
                    link: CanonicalResource {
                        key: bookmark.key.clone(),
                        original_url: bookmark.dto.url.clone(),
                    },
                    release_id,
                    album_title: bookmark.dto.album_name.clone(),
                    album_artist: bookmark.dto.album_artist.clone(),
                    total_tracks: None,
                    search_origin: false,
                })
            })
            .collect();
        let reason = state.waiting_reason();
        state
            .queue
            .enqueue_requests(requests, &settings, reason, None);
        for id in refresh {
            self.resolve_bookmark(&mut state, id);
        }
        Ok(report)
    }

    pub fn resolve_bookmark(self: &Arc<Self>, state: &mut AppState, id: u64) {
        let Some(bookmark) = state.bookmarks.get(&id) else {
            return;
        };
        let Some(account) = state.account.clone().filter(|_| !state.closing) else {
            state.bookmark_refresh.insert(id);
            return;
        };
        let Some(fingerprint) = state.fingerprint.clone() else {
            return;
        };
        state.bookmark_refresh.remove(&id);
        let epoch = state.account_epoch;
        if !state.bookmark_requests.insert((id, epoch)) {
            return;
        }
        let key = bookmark.key.clone();
        let activity_at = state.bookmark_activity.get(&id).copied();
        let expand_activity = activity_at.is_some()
            && !matches!(
                key.kind,
                crate::qobuz::ResourceKind::Album | crate::qobuz::ResourceKind::Track
            );
        let app = self.clone();
        let cancel = state.account_cancel.clone();
        let params = BookmarkResolveParams {
            id,
            epoch,
            key,
            account,
            fingerprint,
            activity_at,
            expand_activity,
        };
        self.spawn_task(async move {
            resolve_bookmark_task(app, cancel, params).await;
        });
    }
}

struct BookmarkResolveParams {
    id: u64,
    epoch: u64,
    key: ResourceKey,
    account: Credentials,
    fingerprint: String,
    activity_at: Option<i64>,
    expand_activity: bool,
}

async fn resolve_bookmark_task(
    app: Arc<App>,
    cancel: CancellationToken,
    params: BookmarkResolveParams,
) {
    let result = tokio::select! {
        _ = cancel.cancelled() => None,
        result = fetch_bookmark_update(&app, &params.key, &params.account, params.expand_activity) => Some(result),
    };
    if result.as_ref().is_some_and(|result| {
        result
            .as_ref()
            .is_err_and(|error| error.code == "invalid_token")
    }) {
        app.reject_runtime_account(params.epoch);
    }
    let writer = app.clone();
    let _ = tokio::task::spawn_blocking(move || apply_bookmark_resolution(&writer, params, result))
        .await;
}

async fn fetch_bookmark_update(
    app: &App,
    key: &ResourceKey,
    account: &Credentials,
    expand_activity: bool,
) -> std::result::Result<
    (
        crate::qobuz::BookmarkSummary,
        Vec<crate::search::activity::Credit>,
    ),
    crate::qobuz::QobuzError,
> {
    let _worker = app.bookmark_workers.acquire().await.ok();
    let mut summary = app.qobuz.resolve_bookmark_summary(key, account).await?;
    if let Some(url) = &summary.thumbnail_url {
        summary.thumbnail = app.media.thumbnail(url).await;
    }
    let credits = if expand_activity {
        let resolved = tokio::time::timeout(
            Duration::from_secs(8),
            app.qobuz
                .resolve_resource_for_job(key, account, false, false),
        )
        .await;
        resolved
            .ok()
            .and_then(std::result::Result::ok)
            .map(|plan| {
                plan.tracks
                    .iter()
                    .filter_map(|track| {
                        crate::search::activity::Credit::from_track(track, key.kind)
                    })
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    } else {
        summary.activity.iter().cloned().collect::<Vec<_>>()
    };
    Ok((summary, credits))
}

fn apply_bookmark_resolution(
    writer: &App,
    params: BookmarkResolveParams,
    result: Option<
        std::result::Result<
            (
                crate::qobuz::BookmarkSummary,
                Vec<crate::search::activity::Credit>,
            ),
            crate::qobuz::QobuzError,
        >,
    >,
) {
    let mut state = writer.state();
    state.bookmark_requests.remove(&(params.id, params.epoch));
    if state.account_epoch != params.epoch || state.closing {
        return;
    }
    let Some(mut next) = state.bookmarks.get(&params.id).cloned() else {
        return;
    };
    let Some(result) = result else {
        return;
    };
    let credits = match result {
        Ok((summary, credits)) => {
            next.update(summary, params.fingerprint);
            credits
        }
        Err(error) => {
            next.dto.reason = Some(error.message);
            Vec::new()
        }
    };
    let saved = if let Some(at) = params.activity_at {
        writer
            .storage
            .save_bookmarks_with_activity(std::slice::from_ref(&next), &[], &credits, at)
    } else {
        writer.storage.save_bookmarks([&next])
    };
    if let Err(error) = saved {
        next.dto.reason = Some(error.message);
    } else if !credits.is_empty() {
        state.bookmark_activity.remove(&params.id);
    }
    state.bookmarks.insert(params.id, next);
    state.bookmarks_changed();
}
