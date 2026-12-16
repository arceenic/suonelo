use super::super::{Credentials, QobuzClient, QobuzError, f64_value, nonempty, u32_value};
use super::editions::{best_artist_editions, filtered_releases, is_album_release};
use super::paginated::no_tracks_error;
use super::{
    BookmarkSummary, ResolvedResource, ResolvedTrack, ResourceKey, ResourceKind, album_version,
    identity, resolved_track, resource_title, thumbnail_source, unavailable_for_account,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

type JobOutcome = Result<(String, Option<String>, Vec<ResolvedTrack>, Option<String>), QobuzError>;

impl QobuzClient {
    pub async fn resolve_bookmark_summary(
        &self,
        key: &ResourceKey,
        credentials: &Credentials,
    ) -> Result<BookmarkSummary, QobuzError> {
        let (endpoint, param) = key.kind.endpoint();
        let params = vec![(param, key.id.clone()), ("limit", "1".to_owned())];
        let value = self.metadata(endpoint, params, credentials).await?;
        let preview_only = credentials.access_mode.allows_preview_selection();
        if let Some(error) = unavailable_for_account(&value, preview_only) {
            return Err(error);
        }
        let album = match key.kind {
            ResourceKind::Album => Some(&value),
            ResourceKind::Track if value["album"].is_object() => Some(&value["album"]),
            _ => None,
        };
        let title = album
            .and_then(|a| nonempty(&a["title"]).map(str::to_owned))
            .unwrap_or_else(|| resource_title(key, &value));
        Ok(BookmarkSummary {
            title,
            album_artist: album
                .and_then(|a| nonempty(&a["artist"]["name"]))
                .map(str::to_owned),
            album_name: album.and_then(|a| nonempty(&a["title"])).map(str::to_owned),
            edition: album.and_then(album_version),
            bit_depth: album
                .and_then(|a| u32_value(&a["maximum_bit_depth"]))
                .filter(|depth| *depth > 0),
            sample_rate: album.and_then(|a| f64_value(&a["maximum_sampling_rate"])),
            thumbnail_url: match key.kind {
                ResourceKind::Album | ResourceKind::Track => album.and_then(thumbnail_source),
                ResourceKind::Artist => thumbnail_source(&value),
                _ => None,
            },
            thumbnail: None,
            activity: bookmark_activity(key.kind, &value),
        })
    }

    pub async fn resolve_resource_for_job(
        &self,
        key: &ResourceKey,
        credentials: &Credentials,
        limited_to_album_releases: bool,
        smart_discography: bool,
    ) -> Result<ResolvedResource, QobuzError> {
        let (title, edition, tracks, portrait) = match key.kind {
            ResourceKind::Album => {
                self.resolve_album_job(key, credentials, limited_to_album_releases)
                    .await?
            }
            ResourceKind::Track => self.resolve_track_job(key, credentials).await?,
            ResourceKind::Playlist => self.resolve_playlist_job(key, credentials).await?,
            ResourceKind::Artist | ResourceKind::Label => {
                self.resolve_collection_job(
                    key,
                    credentials,
                    limited_to_album_releases,
                    smart_discography,
                )
                .await?
            }
        };
        if tracks.is_empty() {
            return Err(no_tracks_error());
        }
        let thumbnail_url = match key.kind {
            ResourceKind::Album | ResourceKind::Track => tracks
                .first()
                .and_then(|track| thumbnail_source(&track.album)),
            ResourceKind::Artist => portrait,
            _ => None,
        };
        Ok(ResolvedResource {
            title,
            edition,
            tracks,
            thumbnail_url,
            thumbnail: None,
        })
    }

    async fn resolve_album_job(
        &self,
        key: &ResourceKey,
        credentials: &Credentials,
        limited_to_album_releases: bool,
    ) -> JobOutcome {
        let preview_only = credentials.access_mode.allows_preview_selection();
        let (album, entries) = self.fetch_album(&key.id, credentials).await?;
        if let Some(error) = unavailable_for_account(&album, preview_only) {
            return Err(error);
        }
        if limited_to_album_releases && !is_album_release(&album) {
            return Err(filtered_releases());
        }
        let title = resource_title(key, &album);
        let edition = album_version(&album);
        let tracks = entries
            .into_iter()
            .map(|entry| resolved_track(entry, album.clone(), None, preview_only))
            .collect();
        Ok((title, edition, tracks, None))
    }

    async fn resolve_track_job(&self, key: &ResourceKey, credentials: &Credentials) -> JobOutcome {
        let preview_only = credentials.access_mode.allows_preview_selection();
        let track = self
            .metadata("track/get", vec![("track_id", key.id.clone())], credentials)
            .await?;
        if let Some(error) = unavailable_for_account(&track, preview_only) {
            return Err(error);
        }
        let album_id = identity(&track["album"]["id"]).ok_or_else(|| {
            QobuzError::invalid_response("Qobuz did not identify the album for this track.")
        })?;
        let (album, _) = self.fetch_album(&album_id, credentials).await?;
        if let Some(error) = unavailable_for_account(&album, preview_only) {
            return Err(error);
        }
        let title = resource_title(key, &track);
        let edition = album_version(&album);
        let resolved = resolved_track(track, album, None, preview_only);
        Ok((title, edition, vec![resolved], None))
    }

    async fn resolve_playlist_job(
        &self,
        key: &ResourceKey,
        credentials: &Credentials,
    ) -> JobOutcome {
        let preview_only = credentials.access_mode.allows_preview_selection();
        let (playlist, entries) = self.paginated(key, "tracks", true, credentials).await?;
        let mut albums: HashMap<String, Result<Arc<Value>, QobuzError>> = HashMap::new();
        let mut tracks = Vec::with_capacity(entries.len());
        for track in entries {
            let (album, failure) = match identity(&track["album"]["id"]) {
                Some(id) => {
                    if !albums.contains_key(&id) {
                        let loaded = match self.fetch_album(&id, credentials).await {
                            Ok((album, _)) => Ok(album),
                            Err(error) if error.code == "resource_unavailable" => Err(error),
                            Err(error) => return Err(error),
                        };
                        albums.insert(id.clone(), loaded);
                    }
                    match &albums[&id] {
                        Ok(album) => (album.clone(), unavailable_for_account(album, preview_only)),
                        Err(error) => (Arc::new(track["album"].clone()), Some(error.clone())),
                    }
                }
                None => (
                    Arc::new(track["album"].clone()),
                    Some(QobuzError::new(
                        "resource_unavailable",
                        "This playlist entry has no available album.",
                        false,
                    )),
                ),
            };
            tracks.push(resolved_track(track, album, failure, preview_only));
        }
        Ok((resource_title(key, &playlist), None, tracks, None))
    }

    async fn resolve_collection_job(
        &self,
        key: &ResourceKey,
        credentials: &Credentials,
        limited_to_album_releases: bool,
        smart_discography: bool,
    ) -> JobOutcome {
        let preview_only = credentials.access_mode.allows_preview_selection();
        let (resource, mut entries) = self.paginated(key, "albums", true, credentials).await?;
        let portrait = (key.kind == ResourceKind::Artist)
            .then(|| thumbnail_source(&resource))
            .flatten();
        if limited_to_album_releases {
            entries.retain(|entry| {
                (entry["release_type"].is_null() || entry["release_type"] == "album")
                    && entry["artist"]["name"] != "Various Artists"
            });
        }
        if key.kind == ResourceKind::Artist && smart_discography {
            let artist = resource.clone();
            entries = tokio::task::spawn_blocking(move || best_artist_editions(&artist, entries))
                .await
                .map_err(|_| {
                    QobuzError::invalid_response("Could not compare the artist's album editions.")
                })?;
        }
        let tracks = self
            .collect_collection_tracks(
                entries,
                credentials,
                limited_to_album_releases,
                preview_only,
            )
            .await?;
        Ok((resource_title(key, &resource), None, tracks, portrait))
    }

    async fn collect_collection_tracks(
        &self,
        entries: Vec<Value>,
        credentials: &Credentials,
        limited_to_album_releases: bool,
        preview_only: bool,
    ) -> Result<Vec<ResolvedTrack>, QobuzError> {
        let mut tracks = Vec::new();
        let mut seen = HashSet::new();
        let mut unavailable_release = None;
        let mut filtered = limited_to_album_releases && entries.is_empty();
        for entry in entries {
            let Some(album_id) = identity(&entry["id"]) else {
                continue;
            };
            if !seen.insert(album_id.clone()) {
                continue;
            }
            match self.fetch_album(&album_id, credentials).await {
                Ok((album, entries)) => {
                    if limited_to_album_releases && !is_album_release(&album) {
                        filtered = true;
                        continue;
                    }
                    let failure = unavailable_for_account(&album, preview_only);
                    tracks.extend(entries.into_iter().map(|entry| {
                        resolved_track(entry, album.clone(), failure.clone(), preview_only)
                    }));
                }
                Err(error) if error.code == "resource_unavailable" => {
                    unavailable_release = Some(error)
                }
                Err(error) => return Err(error),
            }
        }
        if tracks.is_empty()
            && let Some(error) = unavailable_release
        {
            return Err(error);
        }
        if tracks.is_empty() && filtered {
            return Err(filtered_releases());
        }
        Ok(tracks)
    }
}

fn bookmark_activity(kind: ResourceKind, value: &Value) -> Option<crate::search::activity::Credit> {
    let search_kind = match kind {
        ResourceKind::Album => super::super::search::Kind::Album,
        ResourceKind::Track => super::super::search::Kind::Track,
        _ => return None,
    };
    super::super::search::row(search_kind, value, None)
        .and_then(|row| crate::search::activity::Credit::from_row(&row))
}
