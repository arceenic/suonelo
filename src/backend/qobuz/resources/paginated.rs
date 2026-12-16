use super::super::{Credentials, Params, QobuzClient, QobuzError, u32_value};
use super::editions::{filtered_releases, is_album_release};
use super::{
    CATALOG_LIMIT, PAGE_SIZE, ResolvedResource, ResolvedTrack, ResourceKey, ResourceKind,
    album_version, identity, resolved_track, resource_title, thumbnail_source, unavailable,
    unavailable_for_account,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

impl QobuzClient {
    pub async fn resolve_album_tracks(
        &self,
        album_id: &str,
        selected_track_ids: Option<&BTreeSet<String>>,
        credentials: &Credentials,
        limited_to_album_releases: bool,
    ) -> Result<ResolvedResource, QobuzError> {
        let preview_only = credentials.access_mode.allows_preview_selection();
        let (album, entries) = self.fetch_album(album_id, credentials).await?;
        if let Some(error) = unavailable_for_account(&album, preview_only) {
            return Err(error);
        }
        if selected_track_ids.is_none() && limited_to_album_releases && !is_album_release(&album) {
            return Err(filtered_releases());
        }
        let key = ResourceKey {
            kind: ResourceKind::Album,
            id: album_id.to_owned(),
        };
        let title = resource_title(&key, &album);
        let edition = album_version(&album);
        let tracks = match selected_track_ids {
            None => entries
                .into_iter()
                .map(|entry| resolved_track(entry, album.clone(), None, preview_only))
                .collect(),
            Some(ids) => {
                self.collect_selected_tracks(entries, ids, &album, credentials, preview_only)
                    .await?
            }
        };
        if tracks.is_empty() {
            return Err(no_tracks_error());
        }
        let thumbnail_url = tracks
            .first()
            .and_then(|track| thumbnail_source(&track.album));
        Ok(ResolvedResource {
            title,
            edition,
            tracks,
            thumbnail_url,
            thumbnail: None,
        })
    }

    async fn collect_selected_tracks(
        &self,
        entries: Vec<Value>,
        ids: &BTreeSet<String>,
        album: &Arc<Value>,
        credentials: &Credentials,
        preview_only: bool,
    ) -> Result<Vec<ResolvedTrack>, QobuzError> {
        let mut tracks = Vec::new();
        let mut found = HashSet::new();
        for entry in entries {
            if let Some(id) = identity(&entry["id"])
                && ids.contains(&id)
            {
                found.insert(id);
                tracks.push(resolved_track(entry, album.clone(), None, preview_only));
            }
        }
        let mut used_fallback = false;
        for missing_id in ids {
            if found.contains(missing_id) {
                continue;
            }
            let track = self
                .metadata(
                    "track/get",
                    vec![("track_id", missing_id.clone())],
                    credentials,
                )
                .await?;
            let failure = unavailable_for_account(&track, preview_only);
            tracks.push(resolved_track(track, album.clone(), failure, preview_only));
            used_fallback = true;
        }
        if used_fallback {
            tracks.sort_by(|a, b| (a.disc, a.number, &a.id).cmp(&(b.disc, b.number, &b.id)));
        }
        Ok(tracks)
    }

    pub(super) async fn fetch_album(
        &self,
        album_id: &str,
        credentials: &Credentials,
    ) -> Result<(Arc<Value>, Vec<Value>), QobuzError> {
        let key = ResourceKey {
            kind: ResourceKind::Album,
            id: album_id.to_owned(),
        };
        let (mut album, tracks) = self.paginated(&key, "tracks", false, credentials).await?;
        if let Some(metadata) = album.as_object_mut() {
            let max_disc = tracks
                .iter()
                .filter_map(|track| u32_value(&track["media_number"]))
                .max()
                .unwrap_or(1);
            let media_count = metadata.get("media_count").and_then(u32_value).unwrap_or(1);
            metadata.insert(
                "media_count".to_owned(),
                Value::from(media_count.max(max_disc)),
            );
            metadata.insert("tracks_count".to_owned(), Value::from(tracks.len() as u64));
            metadata
                .entry("id")
                .or_insert_with(|| Value::from(album_id));
        }
        Ok((Arc::new(album), tracks))
    }

    pub(super) async fn paginated(
        &self,
        key: &ResourceKey,
        collection: &'static str,
        request_extra: bool,
        credentials: &Credentials,
    ) -> Result<(Value, Vec<Value>), QobuzError> {
        let (endpoint, param) = key.kind.endpoint();
        let mut resource = Value::Null;
        let mut entries = Vec::new();
        let mut expected = None;
        let mut last_album_page = Vec::new();
        loop {
            let offset = entries.len();
            let mut params: Params = vec![
                (param, key.id.clone()),
                ("offset", offset.to_string()),
                ("limit", PAGE_SIZE.to_string()),
            ];
            if request_extra {
                params.push(("extra", collection.to_owned()));
            }
            let mut page = self.metadata(endpoint, params, credentials).await?;
            if offset == 0
                && request_extra
                && let Some(error) = unavailable_for_account(
                    &page,
                    credentials.access_mode.allows_preview_selection(),
                )
            {
                return Err(error);
            }
            expected = page[collection]["total"]
                .as_u64()
                .or_else(|| page[format!("{collection}_count")].as_u64())
                .and_then(|count| usize::try_from(count).ok())
                .filter(|count| *count > 0)
                .or(expected);
            let items = extract_page_items(&mut page, collection);
            let count = items.len();
            if offset == 0 {
                page.as_object_mut()
                    .ok_or_else(|| {
                        QobuzError::invalid_response("Qobuz returned invalid catalog metadata.")
                    })?
                    .remove(collection);
                resource = page;
            }
            if count == 0 {
                break;
            }
            if key.kind == ResourceKind::Album {
                let ids: Vec<_> = items.iter().map(|item| identity(&item["id"])).collect();
                if ids == last_album_page {
                    return Err(QobuzError::invalid_response(
                        "Qobuz returned the same album track page more than once.",
                    ));
                }
                last_album_page = ids;
            }
            entries.extend(items);
            if entries.len() > CATALOG_LIMIT || expected.is_some_and(|total| total > CATALOG_LIMIT)
            {
                return Err(catalog_limit_error());
            }
            if expected.is_some_and(|total| entries.len() >= total)
                || (expected.is_none() && count < PAGE_SIZE)
            {
                break;
            }
        }
        if expected.is_some_and(|total| entries.len() < total) && unavailable(&resource).is_none() {
            return Err(QobuzError::invalid_response(
                "Qobuz returned fewer catalog entries than it advertised.",
            ));
        }
        Ok((resource, entries))
    }
}

fn extract_page_items(page: &mut Value, collection: &str) -> Vec<Value> {
    std::mem::take(&mut page[collection])
        .as_object_mut()
        .and_then(|container| container.remove("items"))
        .and_then(|items| match items {
            Value::Array(items) => Some(items),
            _ => None,
        })
        .unwrap_or_default()
}

pub(super) fn no_tracks_error() -> QobuzError {
    QobuzError::new(
        "resource_unavailable",
        "Qobuz returned no audio tracks for this resource.",
        false,
    )
}

fn catalog_limit_error() -> QobuzError {
    QobuzError::new(
        "catalog_limit",
        "This catalog contains more than 100,000 entries. Submit individual albums instead.",
        false,
    )
}
