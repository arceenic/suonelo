pub(in crate::qobuz) mod dto;
mod row_parse;

use super::{Credentials, Params, QobuzClient, QobuzError, serde_helpers::valid_id};
use dto::{CatalogItemWire, CatalogPageWire, CatalogSearchWire};
pub use row_parse::row;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;
use std::sync::Arc;

pub const PAGE_SIZE: usize = 20;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Album,
    Track,
    Artist,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Album, Self::Track, Self::Artist];

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Album => 0,
            Self::Track => 1,
            Self::Artist => 2,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Track => "track",
            Self::Artist => "artist",
        }
    }

    fn search_endpoint(self) -> &'static str {
        match self {
            Self::Album => "album/search",
            Self::Track => "track/search",
            Self::Artist => "artist/search",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Deserialize, Serialize)]
pub struct Id {
    pub kind: Kind,
    pub id: String,
}

impl Id {
    pub fn valid(&self) -> bool {
        match self.kind {
            Kind::Album => !self.id.is_empty() && self.id != "0" && valid_id(&self.id),
            Kind::Track | Kind::Artist => self
                .id
                .parse::<u64>()
                .is_ok_and(|id| id > 0 && id.to_string() == self.id),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Credit {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub key: Id,
    pub title: String,
    pub credits: Vec<Credit>,
    pub byline: Option<String>,
    pub edition: Option<String>,
    pub date: Option<String>,
    pub genre_id: Option<u32>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<f64>,
    pub hires: Option<bool>,
    pub explicit: Option<bool>,
    pub streamable: Option<bool>,
    pub track_count: Option<u32>,
    pub disc: Option<u32>,
    pub number: Option<u32>,
    pub duration: Option<u32>,
    #[serde(skip)]
    pub artwork: Option<String>,
    #[serde(skip)]
    pub primary_credit: Option<String>,
    #[serde(skip)]
    pub parent: Option<Arc<Row>>,
    pub release: Option<String>,
}

pub(crate) fn sanitize_query(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.is_ascii() && trimmed.len() <= 512 && !trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Some(trimmed.to_owned());
    }
    let mut cleaned = String::with_capacity(trimmed.len().min(512));
    for ch in trimmed.chars().filter(|c| !c.is_control()).take(512) {
        cleaned.push(ch);
    }
    let final_trimmed = cleaned.trim();
    if final_trimmed.is_empty() {
        None
    } else if final_trimmed.len() == cleaned.len() {
        Some(cleaned)
    } else {
        Some(final_trimmed.to_owned())
    }
}

pub struct Page {
    pub rows: Vec<Row>,
    pub offset: usize,
    pub length: usize,
    pub total: Option<usize>,
    pub ids: Vec<Option<String>>,
}

fn paging(offset: usize) -> Params {
    vec![
        ("limit", PAGE_SIZE.to_string()),
        ("offset", offset.to_string()),
    ]
}

impl QobuzClient {
    pub async fn search_catalog(
        &self,
        query: &str,
        account: &Credentials,
    ) -> Result<Vec<(Kind, Result<Page, QobuzError>)>, QobuzError> {
        let mut params = paging(0);
        params.push(("query", query.to_owned()));
        let mut response: CatalogSearchWire = self
            .catalog_typed("catalog/search", params, account)
            .await?;
        Ok(Kind::ALL
            .into_iter()
            .map(|kind| {
                let page = response
                    .group_mut(kind)
                    .map(std::mem::take)
                    .unwrap_or_default()
                    .into_page(kind, 0, None);
                (kind, page)
            })
            .collect())
    }

    #[cfg(test)]
    pub async fn suggest_catalog(
        &self,
        query: &str,
        account: &Credentials,
    ) -> Result<Value, QobuzError> {
        let Some(query) = sanitize_query(query) else {
            return Ok(Value::Object(Default::default()));
        };
        let params = vec![
            ("query", query),
            ("limit", "6".to_owned()),
            ("offset", "0".to_owned()),
        ];
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.metadata("catalog/search", params, account),
        )
        .await
        .map_err(|_| QobuzError::new("api_timeout", "Suggestion lookup timed out.", true))?
    }

    /// Typed fast path for `search::suggest::suggest`, bypassing `serde_json::Value` DOM construction.
    pub(crate) async fn suggest_catalog_candidates(
        &self,
        query: &str,
        account: &Credentials,
    ) -> Result<Vec<Row>, QobuzError> {
        let Some(query) = sanitize_query(query) else {
            return Ok(Vec::new());
        };
        let params = vec![
            ("query", query),
            ("limit", "6".to_owned()),
            ("offset", "0".to_owned()),
        ];
        let response: CatalogSearchWire = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.catalog_typed("catalog/search", params, account),
        )
        .await
        .map_err(|_| QobuzError::new("api_timeout", "Suggestion lookup timed out.", true))??;
        let mut rows = Vec::new();
        for (group, kind) in [
            (response.albums, Kind::Album),
            (response.tracks, Kind::Track),
            (response.artists, Kind::Artist),
        ] {
            if let Some(items) = group.and_then(|page| page.items) {
                rows.extend(
                    items
                        .0
                        .into_iter()
                        .filter_map(|item| item.into_row(kind, None, false)),
                );
            }
        }
        Ok(rows)
    }

    pub async fn search_page(
        &self,
        query: &str,
        kind: Kind,
        offset: usize,
        account: &Credentials,
    ) -> Result<Page, QobuzError> {
        let mut params = paging(offset);
        params.push(("query", query.to_owned()));
        let mut response: CatalogSearchWire = self
            .catalog_typed(kind.search_endpoint(), params, account)
            .await?;
        response
            .group_mut(kind)
            .map(std::mem::take)
            .unwrap_or_default()
            .into_page(kind, offset, None)
    }

    pub async fn search_detail(
        &self,
        key: &Id,
        offset: usize,
        account: &Credentials,
    ) -> Result<(Row, Option<Page>), QobuzError> {
        let mut params = paging(offset);
        let (endpoint, id_param, collection) = match key.kind {
            Kind::Album => ("album/get", "album_id", Some(Kind::Track)),
            Kind::Track => ("track/get", "track_id", None),
            Kind::Artist => {
                params.push(("extra", "albums".into()));
                ("artist/get", "artist_id", Some(Kind::Album))
            }
        };
        params.push((id_param, key.id.clone()));
        let mut response: CatalogItemWire = self.catalog_typed(endpoint, params, account).await?;
        let collection_page: Option<CatalogPageWire> = match collection {
            Some(Kind::Track) => response.tracks.take(),
            Some(Kind::Album) => response.albums.take(),
            _ => None,
        };
        let detail = response
            .into_row(key.kind, None, false)
            .filter(|row| row.key == *key)
            .ok_or_else(|| {
                QobuzError::invalid_response("Qobuz did not return the requested catalog item.")
            })?;
        let page = collection
            .map(|kind| {
                let parent = (key.kind == Kind::Album).then(|| Arc::new(detail.clone()));
                collection_page
                    .unwrap_or_default()
                    .into_page(kind, offset, parent)
            })
            .transpose()?;
        Ok((detail, page))
    }
}

#[cfg(test)]
mod tests;
