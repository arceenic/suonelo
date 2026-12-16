use super::super::serde_helpers::{
    FlexBool, FlexF64, FlexId, FlexImage, FlexText, FlexU32, FlexUsize, FlexVec, StringOrVec,
};
use super::{Credit, Id, Kind, Page, Row};
use crate::qobuz::QobuzError;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Clone, Debug, Default, Deserialize)]
pub(in crate::qobuz) struct NamedWire {
    #[serde(default)]
    pub id: FlexId,
    #[serde(default)]
    pub name: FlexText,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::qobuz) struct GenreIdWire {
    #[serde(default)]
    pub id: FlexU32,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::qobuz) struct CreditItemWire {
    #[serde(default)]
    pub id: FlexId,
    #[serde(default)]
    pub name: FlexText,
    #[serde(default)]
    pub roles: StringOrVec,
}

impl CreditItemWire {
    fn is_main(&self) -> bool {
        self.roles.0.iter().any(|role| {
            role.eq_ignore_ascii_case("main-artist") || role.eq_ignore_ascii_case("main artist")
        })
    }

    fn into_credit(self) -> Option<Credit> {
        let id = self.id.0?;
        if !(Id {
            kind: Kind::Artist,
            id: id.clone(),
        })
        .valid()
        {
            return None;
        }
        Some(Credit {
            id,
            name: self.name.0?,
        })
    }
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::qobuz) struct CatalogItemWire {
    #[serde(default)]
    pub id: FlexId,
    #[serde(default)]
    pub title: FlexText,
    #[serde(default)]
    pub name: FlexText,
    #[serde(default)]
    pub version: FlexText,
    #[serde(default)]
    pub release_date_original: FlexText,
    #[serde(default)]
    pub displayable: FlexBool,
    #[serde(default)]
    pub hires: FlexBool,
    #[serde(default)]
    pub parental_warning: FlexBool,
    #[serde(default)]
    pub streamable: FlexBool,
    #[serde(default)]
    pub tracks_count: FlexU32,
    #[serde(default)]
    pub media_number: FlexU32,
    #[serde(default)]
    pub track_number: FlexU32,
    #[serde(default)]
    pub duration: FlexU32,
    #[serde(default)]
    pub maximum_bit_depth: FlexU32,
    #[serde(default)]
    pub maximum_sampling_rate: FlexF64,
    #[serde(default)]
    pub artist: Option<NamedWire>,
    #[serde(default)]
    pub performer: Option<NamedWire>,
    #[serde(default)]
    pub artists: FlexVec<CreditItemWire>,
    #[serde(default)]
    pub genre: Option<GenreIdWire>,
    #[serde(default)]
    pub image: Option<FlexImage>,
    #[serde(default)]
    pub picture: Option<FlexImage>,
    #[serde(default)]
    pub album: Option<Box<CatalogItemWire>>,
    #[serde(default)]
    pub tracks: Option<CatalogPageWire>,
    #[serde(default)]
    pub albums: Option<CatalogPageWire>,
}

#[derive(Debug, Default, Deserialize)]
pub(in crate::qobuz) struct CatalogPageWire {
    #[serde(default)]
    pub items: Option<FlexVec<CatalogItemWire>>,
    #[serde(default)]
    pub total: FlexUsize,
    #[serde(default)]
    pub offset: FlexUsize,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CatalogSearchWire {
    #[serde(default)]
    pub albums: Option<CatalogPageWire>,
    #[serde(default)]
    pub tracks: Option<CatalogPageWire>,
    #[serde(default)]
    pub artists: Option<CatalogPageWire>,
}

impl CatalogSearchWire {
    pub(super) fn group_mut(&mut self, kind: Kind) -> Option<&mut CatalogPageWire> {
        match kind {
            Kind::Album => self.albums.as_mut(),
            Kind::Track => self.tracks.as_mut(),
            Kind::Artist => self.artists.as_mut(),
        }
    }
}

fn is_iso_date(text: &String) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

fn credit_from_named(named: Option<NamedWire>) -> (Option<Credit>, Option<String>) {
    let Some(named) = named else {
        return (None, None);
    };
    let byline = named.name.0.clone();
    let credit = named.id.0.and_then(|id| {
        if !(Id {
            kind: Kind::Artist,
            id: id.clone(),
        })
        .valid()
        {
            return None;
        }
        Some(Credit {
            id,
            name: named.name.0?,
        })
    });
    (credit, byline)
}

impl CatalogItemWire {
    pub(in crate::qobuz) fn into_row(
        self,
        kind: Kind,
        parent: Option<Arc<Row>>,
        allow_undisplayable: bool,
    ) -> Option<Row> {
        if !allow_undisplayable && parent.is_none() && self.displayable.0 == Some(false) {
            return None;
        }
        let key = Id {
            kind,
            id: self.id.0?,
        };
        if !key.valid() {
            return None;
        }
        let title = if kind == Kind::Artist {
            self.name.0
        } else {
            self.title.0
        }?;
        let primary_wire = match kind {
            Kind::Album => self.artist,
            Kind::Track => self.performer,
            Kind::Artist => None,
        };
        let (primary_credit, byline) = credit_from_named(primary_wire);
        let mut credits: Vec<Credit> = primary_credit.iter().cloned().collect();
        for item in self.artists.0.into_iter().filter(CreditItemWire::is_main) {
            if let Some(person) = item.into_credit()
                && !credits.iter().any(|current| current.id == person.id)
            {
                credits.push(person);
            }
        }
        let fallback_album_id = (kind == Kind::Track)
            .then(|| self.album.as_ref().and_then(|a| a.id.0.clone()))
            .flatten();
        let parent = if kind == Kind::Track {
            parent.or_else(|| {
                self.album
                    .and_then(|album| album.into_row(Kind::Album, None, false))
                    .map(Arc::new)
            })
        } else {
            None
        };
        let release = parent
            .as_ref()
            .map(|row| row.key.id.clone())
            .or(fallback_album_id);
        let artwork = [self.image.as_ref(), self.picture.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|img| img.find_small_first(crate::net_url::sanitize_qobuz_artwork_url))
            .or_else(|| parent.as_ref()?.artwork.clone());
        Some(Row {
            key,
            title,
            credits,
            byline,
            edition: self.version.0,
            date: self.release_date_original.0.filter(is_iso_date),
            genre_id: self.genre.and_then(|g| g.id.0),
            bit_depth: self.maximum_bit_depth.0,
            sample_rate: self.maximum_sampling_rate.0,
            hires: self.hires.0,
            explicit: self.parental_warning.0,
            streamable: self.streamable.0,
            track_count: self.tracks_count.0,
            disc: self.media_number.0,
            number: self.track_number.0,
            duration: self.duration.0,
            artwork,
            primary_credit: primary_credit.map(|c| c.id),
            parent,
            release,
        })
    }
}

impl CatalogPageWire {
    pub(in crate::qobuz) fn into_page(
        self,
        kind: Kind,
        offset: usize,
        parent: Option<Arc<Row>>,
    ) -> Result<Page, QobuzError> {
        let items = self
            .items
            .ok_or_else(|| QobuzError::invalid_response("Qobuz omitted a catalog results page."))?
            .0;
        if self.offset.0.is_some_and(|reported| reported != offset) && !items.is_empty() {
            return Err(QobuzError::invalid_response(
                "Qobuz returned a different catalog page than requested.",
            ));
        }
        let length = items.len();
        let mut rows = Vec::with_capacity(length);
        let mut ids = Vec::with_capacity(length);
        for item in items {
            ids.push(item.id.0.clone());
            if let Some(row) = item.into_row(kind, parent.clone(), false) {
                rows.push(row);
            }
        }
        Ok(Page {
            rows,
            offset,
            length,
            total: self.total.0,
            ids,
        })
    }
}
