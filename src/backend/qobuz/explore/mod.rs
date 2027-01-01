mod dto;
mod wire;

use super::{Credentials, Params, QobuzClient, QobuzError, search::Row};
use dto::{AlbumWire, FeaturedEnvelope, PlaylistWire};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;

#[cfg(test)]
pub(crate) use super::text::strip_html;

pub const EXPLORE_PAGE_SIZE: usize = 24;
const ALBUM_TRACK_LIMIT: usize = 200;
const PLAYLIST_TRACK_LIMIT: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExploreCategory {
    #[default]
    NewReleases,
    Playlists,
    Essentials,
    TopAlbums,
    Awards,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExploreItemKind {
    Album,
    Playlist,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExploreItem {
    pub id: String,
    pub kind: ExploreItemKind,
    pub title: String,
    pub byline: Option<String>,
    pub date: Option<String>,
    pub edition: Option<String>,
    pub award: Option<String>,
    pub genre_id: Option<u32>,
    pub genre: Option<String>,
    pub track_count: Option<u32>,
    pub duration: Option<u32>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<f64>,
    pub hires: Option<bool>,
    pub explicit: Option<bool>,
    pub streamable: Option<bool>,
    pub description: Option<String>,
    #[serde(skip)]
    pub artwork: Option<String>,
    #[serde(skip)]
    pub detail_artwork: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ExplorePage {
    pub items: Vec<ExploreItem>,
    pub total: Option<usize>,
    pub raw_count: usize,
}

pub fn build_explore_params(
    category: ExploreCategory,
    genres: &[u32],
    limit: usize,
    offset: usize,
) -> (&'static str, Params) {
    let (endpoint, featured_type, genre_param) = match category {
        ExploreCategory::NewReleases => ("album/getFeatured", "new-releases-full", "genre_id"),
        ExploreCategory::Playlists => ("playlist/getFeatured", "editor-picks", "genre_ids"),
        ExploreCategory::Essentials => ("album/getFeatured", "ideal-discography", "genre_id"),
        ExploreCategory::TopAlbums => ("album/getFeatured", "best-sellers", "genre_id"),
        ExploreCategory::Awards => ("album/getFeatured", "press-awards", "genre_id"),
    };
    let mut params = vec![
        ("type", featured_type.to_owned()),
        ("limit", limit.to_string()),
        ("offset", offset.to_string()),
    ];
    if !genres.is_empty() {
        use std::fmt::Write;
        let mut joined = String::with_capacity(genres.len() * 4);
        for (idx, id) in genres.iter().enumerate() {
            if idx > 0 {
                joined.push(',');
            }
            let _ = write!(joined, "{id}");
        }
        params.push((genre_param, joined));
    }
    (endpoint, params)
}

pub(crate) fn validate_qobuz_artwork_url(raw: &str) -> Option<String> {
    crate::net_url::sanitize_qobuz_artwork_url(raw)
}

#[cfg(test)]
pub(crate) fn parse_featured_page(
    response: &Value,
    category: ExploreCategory,
) -> Result<ExplorePage, QobuzError> {
    let mut cloned = response.clone();
    super::clean_metadata(&mut cloned);
    let env: FeaturedEnvelope = serde_json::from_value(cloned)
        .map_err(|_| QobuzError::invalid_response("Qobuz omitted featured catalog items."))?;
    env.into_page(category)
}

#[cfg(test)]
pub(crate) fn parse_playlist_item(value: &Value) -> Option<ExploreItem> {
    let mut cloned = value.clone();
    super::clean_metadata(&mut cloned);
    serde_json::from_value::<PlaylistWire>(cloned)
        .ok()?
        .into_explore_item()
}

#[cfg(test)]
pub(crate) fn parse_album_detail(
    response: &Value,
) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
    let mut cloned = response.clone();
    super::clean_metadata(&mut cloned);
    let wire: AlbumWire = serde_json::from_value(cloned)
        .map_err(|_| QobuzError::invalid_response("Qobuz did not return the requested release."))?;
    wire.into_detail()
}

impl QobuzClient {
    #[cfg(test)]
    pub async fn fetch_explore_page(
        &self,
        category: ExploreCategory,
        genres: &[u32],
        offset: usize,
        account: &Credentials,
    ) -> Result<ExplorePage, QobuzError> {
        self.fetch_explore_page_tagged(category, genres, offset, account, None)
            .await
    }

    pub async fn fetch_explore_page_tagged(
        &self,
        category: ExploreCategory,
        genres: &[u32],
        offset: usize,
        account: &Credentials,
        source: Option<&'static str>,
    ) -> Result<ExplorePage, QobuzError> {
        let (endpoint, params) = build_explore_params(category, genres, EXPLORE_PAGE_SIZE, offset);
        let fallback_params = || {
            let (_, mut p) = build_explore_params(category, genres, EXPLORE_PAGE_SIZE, offset);
            if let Some(pair) = p.iter_mut().find(|(k, _)| *k == "type") {
                pair.1 = "new-releases".to_owned();
            }
            p
        };
        match self
            .catalog_typed_tagged::<FeaturedEnvelope>(endpoint, source, params, account)
            .await
        {
            Ok(envelope) => {
                let page = envelope.into_page(category)?;
                if category == ExploreCategory::NewReleases
                    && page.items.is_empty()
                    && offset == 0
                    && let Ok(fallback) = self
                        .catalog_typed_tagged::<FeaturedEnvelope>(
                            endpoint,
                            source,
                            fallback_params(),
                            account,
                        )
                        .await
                {
                    return fallback.into_page(category);
                }
                Ok(page)
            }
            Err(error)
                if category == ExploreCategory::NewReleases
                    && matches!(
                        error.code,
                        "qobuz_request" | "resource_unavailable" | "invalid_response"
                    ) =>
            {
                let fallback = self
                    .catalog_typed_tagged::<FeaturedEnvelope>(
                        endpoint,
                        source,
                        fallback_params(),
                        account,
                    )
                    .await?;
                fallback.into_page(category)
            }
            Err(error) => Err(error),
        }
    }

    pub async fn fetch_playlist_detail(
        &self,
        playlist_id: &str,
        offset: usize,
        account: &Credentials,
    ) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
        let params = vec![
            ("playlist_id", playlist_id.to_owned()),
            ("extra", "tracks".to_owned()),
            ("limit", PLAYLIST_TRACK_LIMIT.to_string()),
            ("offset", offset.to_string()),
        ];
        self.catalog_typed::<PlaylistWire>("playlist/get", params, account)
            .await?
            .into_detail()
    }

    pub async fn fetch_album_detail(
        &self,
        album_id: &str,
        offset: usize,
        account: &Credentials,
    ) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
        let params = vec![
            ("album_id", album_id.to_owned()),
            ("limit", ALBUM_TRACK_LIMIT.to_string()),
            ("offset", offset.to_string()),
        ];
        self.catalog_typed::<AlbumWire>("album/get", params, account)
            .await?
            .into_detail()
    }
}

#[cfg(test)]
mod tests;
