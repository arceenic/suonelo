use super::{require_account, valid_item_id};
use crate::{
    app::{App, AppState, Destination},
    error::{AppError, Result},
    qobuz::{ResourceKind, explore::ExploreItemKind, normalize_link},
    queue::QueueEntryRequest,
    storage::Bookmark,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreSubmissionRequest {
    pub kind: ExploreItemKind,
    pub id: String,
    #[serde(default)]
    pub track_ids: Vec<String>,
    #[serde(default)]
    pub whole_item: bool,
    pub destination: Destination,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreSubmissionReport {
    pub accepted: usize,
    pub duplicates: usize,
}

fn build_requests(
    state: &AppState,
    req: &ExploreSubmissionRequest,
) -> Result<Vec<QueueEntryRequest>> {
    if !valid_item_id(&req.id) {
        return Err(AppError::invalid("explore", "Invalid catalog item ID."));
    }
    let item = state.explore.find_item(req.kind, &req.id);
    if req.whole_item || req.track_ids.is_empty() {
        let slug = match req.kind {
            ExploreItemKind::Album => "album",
            ExploreItemKind::Playlist => "playlist",
        };
        let link = normalize_link(&format!("https://play.qobuz.com/{slug}/{}", req.id))
            .map_err(|e| AppError::qobuz(e, "explore"))?;
        let mut entry = QueueEntryRequest::from_link(link);
        if req.kind == ExploreItemKind::Album
            && let Some(item) = item
        {
            entry.album_title = Some(item.title.clone());
            entry.album_artist = item.byline.clone();
            entry.total_tracks = item
                .track_count
                .and_then(|c| usize::try_from(c).ok())
                .filter(|c| *c > 0);
        }
        return Ok(vec![entry]);
    }
    let detail_tracks = state.explore.detail_tracks(req.kind, &req.id);
    req.track_ids
        .iter()
        .map(|tid| {
            if !valid_item_id(tid) {
                return Err(AppError::invalid("explore", "Invalid track ID."));
            }
            let link = normalize_link(&format!("https://play.qobuz.com/track/{tid}"))
                .map_err(|e| AppError::qobuz(e, "explore"))?;
            let row = detail_tracks.and_then(|rows| rows.iter().find(|r| r.key.id == *tid));
            let release_id = row
                .and_then(|r| r.release.clone())
                .or_else(|| (req.kind == ExploreItemKind::Album).then(|| req.id.clone()));
            let album_row = row.and_then(|r| r.parent.as_deref());
            Ok(QueueEntryRequest {
                link,
                release_id,
                album_title: album_row.map(|a| a.title.clone()).or_else(|| {
                    (req.kind == ExploreItemKind::Album)
                        .then(|| item.map(|i| i.title.clone()))
                        .flatten()
                }),
                album_artist: album_row.and_then(|a| a.byline.clone()).or_else(|| {
                    (req.kind == ExploreItemKind::Album)
                        .then(|| item.and_then(|i| i.byline.clone()))
                        .flatten()
                }),
                total_tracks: album_row
                    .and_then(|a| a.track_count)
                    .or_else(|| {
                        (req.kind == ExploreItemKind::Album)
                            .then(|| item.and_then(|i| i.track_count))
                            .flatten()
                    })
                    .and_then(|c| usize::try_from(c).ok())
                    .filter(|c| *c > 0),
                search_origin: false,
            })
        })
        .collect()
}

pub fn submit(
    app: &Arc<App>,
    request: ExploreSubmissionRequest,
) -> Result<ExploreSubmissionReport> {
    let mut state = app.state();
    state.ensure_ready()?;
    require_account(&state)?;
    let requests = build_requests(&state, &request)?;
    let reason = state.waiting_reason();
    let mut report = ExploreSubmissionReport::default();
    let mut seen = HashSet::new();
    match request.destination {
        Destination::Downloads => {
            let settings = state.settings.clone();
            let mut accepted = Vec::new();
            for req in requests {
                if !seen.insert(req.link.key.clone())
                    || state.queue.is_duplicate_request(
                        &req.link.key,
                        req.release_id.as_deref(),
                        &settings,
                    )
                {
                    report.duplicates += 1;
                } else {
                    accepted.push(req);
                    report.accepted += 1;
                }
            }
            state
                .queue
                .enqueue_requests(accepted, &settings, reason, None);
        }
        Destination::Bookmarks => {
            let mut next_id = state.next_bookmark;
            let existing: HashSet<_> = state.bookmarks.values().map(|b| b.key.clone()).collect();
            let mut additions = Vec::new();
            for req in requests {
                if !seen.insert(req.link.key.clone()) || existing.contains(&req.link.key) {
                    report.duplicates += 1;
                    continue;
                }
                let mut bookmark = Bookmark::new(next_id, req.link, reason.to_owned());
                next_id += 1;
                if bookmark.key.kind == ResourceKind::Track {
                    bookmark.release_id = req.release_id;
                }
                additions.push(bookmark);
                report.accepted += 1;
            }
            if !additions.is_empty() {
                app.storage.save_bookmarks(&additions)?;
                state.next_bookmark = next_id;
                for bookmark in additions {
                    let id = bookmark.dto.id;
                    state.bookmarks.insert(id, bookmark);
                    app.resolve_bookmark(&mut state, id);
                }
                state.bookmarks_changed();
            }
        }
    }
    Ok(report)
}
