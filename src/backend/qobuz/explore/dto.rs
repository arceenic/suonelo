use super::super::{
    QobuzError,
    search::{
        Kind, Row,
        dto::{CatalogItemWire, CatalogPageWire, CreditItemWire, NamedWire},
    },
    serde_helpers::{
        FlexApiText, FlexBool, FlexF64, FlexId, FlexImage, FlexRawText, FlexText, FlexU32,
        FlexUsize, FlexVec, StringOrVec,
    },
    text::strip_html,
};
use super::{
    ExploreCategory, ExploreItem, ExploreItemKind, ExplorePage, validate_qobuz_artwork_url,
    wire::{AwardWire, GenreWire, extract_detail_tracks, format_version_edition},
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct AlbumWire {
    #[serde(default)]
    pub id: FlexId,
    #[serde(default)]
    pub title: FlexText,
    #[serde(default)]
    pub version: FlexApiText,
    #[serde(default)]
    pub displayable: FlexBool,
    #[serde(default)]
    pub streamable: FlexBool,
    #[serde(default)]
    pub hires: FlexBool,
    #[serde(default)]
    pub parental_warning: FlexBool,
    #[serde(default)]
    pub tracks_count: FlexU32,
    #[serde(default)]
    pub duration: FlexU32,
    #[serde(default)]
    pub maximum_bit_depth: FlexU32,
    #[serde(default)]
    pub maximum_sampling_rate: FlexF64,
    #[serde(default)]
    pub release_date_original: FlexText,
    #[serde(default)]
    pub artist: Option<NamedWire>,
    #[serde(default)]
    pub artists: FlexVec<CreditItemWire>,
    #[serde(default)]
    pub genre: Option<GenreWire>,
    #[serde(default)]
    pub awards: FlexVec<AwardWire>,
    #[serde(default)]
    pub description: FlexRawText,
    #[serde(default)]
    pub image: Option<FlexImage>,
    #[serde(default)]
    pub picture: Option<FlexImage>,
    #[serde(default)]
    pub tracks: Option<CatalogPageWire>,
}

impl AlbumWire {
    pub(super) fn into_explore_item(self, allow_undisplayable: bool) -> Option<ExploreItem> {
        if !allow_undisplayable && self.displayable.0 == Some(false) {
            return None;
        }
        let artwork = [self.image.as_ref(), self.picture.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|img| img.find_large_first(validate_qobuz_artwork_url));
        let detail_artwork = artwork.clone();
        let award = self.awards.0.into_iter().find_map(|a| a.0);
        Some(ExploreItem {
            id: self.id.0?,
            kind: ExploreItemKind::Album,
            title: self.title.0?,
            byline: self.artist.and_then(|a| a.name.0),
            date: self.release_date_original.0,
            edition: format_version_edition(self.version.0.as_deref()),
            award,
            genre_id: self.genre.as_ref().and_then(|g| g.id.0),
            genre: self.genre.and_then(|g| g.name.0),
            track_count: self.tracks_count.0,
            duration: self.duration.0,
            bit_depth: self.maximum_bit_depth.0,
            sample_rate: self.maximum_sampling_rate.0,
            hires: self.hires.0,
            explicit: self.parental_warning.0,
            streamable: self.streamable.0,
            description: self.description.0.as_deref().and_then(strip_html),
            artwork,
            detail_artwork,
        })
    }

    pub(super) fn into_detail(
        mut self,
    ) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
        let tracks_page = self.tracks.take();
        let parent_wire = CatalogItemWire {
            id: self.id.clone(),
            title: self.title.clone(),
            version: FlexText(self.version.0.clone()),
            release_date_original: self.release_date_original.clone(),
            displayable: self.displayable,
            hires: self.hires,
            parental_warning: self.parental_warning,
            streamable: self.streamable,
            tracks_count: self.tracks_count,
            duration: self.duration,
            maximum_bit_depth: self.maximum_bit_depth,
            maximum_sampling_rate: self.maximum_sampling_rate,
            artist: self.artist.clone(),
            artists: FlexVec(std::mem::take(&mut self.artists.0)),
            genre: self
                .genre
                .as_ref()
                .map(|g| super::super::search::dto::GenreIdWire { id: g.id }),
            image: self.image.clone(),
            picture: self.picture.clone(),
            ..Default::default()
        };
        let item = self.into_explore_item(true).ok_or_else(|| {
            QobuzError::invalid_response("Qobuz did not return the requested release.")
        })?;
        let parent = parent_wire.into_row(Kind::Album, None, true).map(Arc::new);
        let (total, raw_count, tracks) =
            extract_detail_tracks(tracks_page, item.track_count, parent);
        Ok((item, tracks, total, raw_count))
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PlaylistWire {
    #[serde(default)]
    pub id: FlexId,
    #[serde(default)]
    pub name: FlexText,
    #[serde(default)]
    pub title: FlexText,
    #[serde(default)]
    pub owner: Option<NamedWire>,
    #[serde(default)]
    pub genre: Option<GenreWire>,
    #[serde(default)]
    pub genres: FlexVec<GenreWire>,
    #[serde(default)]
    pub tracks_count: FlexU32,
    #[serde(default)]
    pub duration: FlexU32,
    #[serde(default)]
    pub description: FlexRawText,
    #[serde(default)]
    pub image_rectangle: StringOrVec,
    #[serde(default)]
    pub images: StringOrVec,
    #[serde(default)]
    pub images300: StringOrVec,
    #[serde(default)]
    pub image_rectangle_mini: StringOrVec,
    #[serde(default)]
    pub images150: StringOrVec,
    #[serde(default)]
    pub image: Option<FlexImage>,
    #[serde(default)]
    pub picture: Option<FlexImage>,
    #[serde(default)]
    pub tracks: Option<CatalogPageWire>,
}

impl PlaylistWire {
    fn hires_artwork(&self) -> Option<String> {
        [
            &self.image_rectangle.0,
            &self.images.0,
            &self.images300.0,
            &self.image_rectangle_mini.0,
            &self.images150.0,
        ]
        .into_iter()
        .flatten()
        .find_map(|s| validate_qobuz_artwork_url(s))
        .or_else(|| {
            [self.image.as_ref(), self.picture.as_ref()]
                .into_iter()
                .flatten()
                .find_map(|img| img.find_small_first(validate_qobuz_artwork_url))
        })
    }

    pub(super) fn into_explore_item(self) -> Option<ExploreItem> {
        let artwork = self.hires_artwork();
        let detail_artwork = artwork.clone();
        let first_genre = self.genres.0.into_iter().next();
        let genre_id = self
            .genre
            .as_ref()
            .and_then(|g| g.id.0)
            .or_else(|| first_genre.as_ref().and_then(|g| g.id.0));
        let genre = self
            .genre
            .and_then(|g| g.name.0)
            .or_else(|| first_genre.and_then(|g| g.name.0));
        Some(ExploreItem {
            id: self.id.0?,
            kind: ExploreItemKind::Playlist,
            title: self.name.0.or(self.title.0)?,
            byline: self.owner.and_then(|o| o.name.0),
            date: None,
            edition: None,
            award: None,
            genre_id,
            genre,
            track_count: self.tracks_count.0,
            duration: self.duration.0,
            bit_depth: None,
            sample_rate: None,
            hires: None,
            explicit: None,
            streamable: None,
            description: self.description.0.as_deref().and_then(strip_html),
            detail_artwork,
            artwork,
        })
    }

    pub(super) fn into_detail(
        mut self,
    ) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
        let tracks_page = self.tracks.take();
        let item = self.into_explore_item().ok_or_else(|| {
            QobuzError::invalid_response("Qobuz did not return the requested playlist.")
        })?;
        let (total, raw_count, tracks) = extract_detail_tracks(tracks_page, item.track_count, None);
        Ok((item, tracks, total, raw_count))
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct FeaturedAlbumsContainer {
    #[serde(default)]
    pub items: Option<FlexVec<AlbumWire>>,
    #[serde(default)]
    pub total: FlexUsize,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct FeaturedPlaylistsContainer {
    #[serde(default)]
    pub items: Option<FlexVec<PlaylistWire>>,
    #[serde(default)]
    pub total: FlexUsize,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct FeaturedEnvelope {
    #[serde(default)]
    pub albums: Option<FeaturedAlbumsContainer>,
    #[serde(default)]
    pub playlists: Option<FeaturedPlaylistsContainer>,
}

impl FeaturedEnvelope {
    pub(super) fn into_page(self, category: ExploreCategory) -> Result<ExplorePage, QobuzError> {
        if category == ExploreCategory::Playlists {
            let container = self.playlists.ok_or_else(|| {
                QobuzError::invalid_response("Qobuz omitted featured catalog items.")
            })?;
            let items_wire = container
                .items
                .ok_or_else(|| {
                    QobuzError::invalid_response("Qobuz omitted featured catalog items.")
                })?
                .0;
            let raw_count = items_wire.len();
            let items = items_wire
                .into_iter()
                .filter_map(PlaylistWire::into_explore_item)
                .collect();
            Ok(ExplorePage {
                items,
                total: container.total.0,
                raw_count,
            })
        } else {
            let container = self.albums.ok_or_else(|| {
                QobuzError::invalid_response("Qobuz omitted featured catalog items.")
            })?;
            let items_wire = container
                .items
                .ok_or_else(|| {
                    QobuzError::invalid_response("Qobuz omitted featured catalog items.")
                })?
                .0;
            let raw_count = items_wire.len();
            let items = items_wire
                .into_iter()
                .filter_map(|item| item.into_explore_item(false))
                .collect();
            Ok(ExplorePage {
                items,
                total: container.total.0,
                raw_count,
            })
        }
    }
}
