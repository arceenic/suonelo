use crate::qobuz::{BookmarkSummary, CanonicalResource, ResourceKey, ResourceKind};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkDto {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub album_artist: Option<String>,
    pub album_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    pub bit_depth: Option<u32>,
    pub sampling_rate: Option<f64>,
    pub reason: Option<String>,
    pub thumbnail: Option<Arc<str>>,
    pub resource_kind: Option<ResourceKind>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Bookmark {
    pub key: ResourceKey,
    pub dto: BookmarkDto,
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_id: Option<String>,
}

impl Bookmark {
    pub fn new(id: u64, link: CanonicalResource, reason: String) -> Self {
        let resource_kind = Some(link.key.kind);
        Self {
            key: link.key,
            dto: BookmarkDto {
                id,
                title: link.original_url.clone(),
                url: link.original_url,
                album_artist: None,
                album_name: None,
                edition: None,
                bit_depth: None,
                sampling_rate: None,
                reason: Some(reason),
                thumbnail: None,
                resource_kind,
            },
            fingerprint: None,
            release_id: None,
        }
    }

    pub fn update(&mut self, summary: BookmarkSummary, fingerprint: String) {
        if let Some(activity) = &summary.activity
            && self.key.kind == ResourceKind::Track
        {
            self.release_id = Some(activity.release.clone());
        }
        self.dto.title = summary.title;
        self.dto.album_artist = summary.album_artist;
        self.dto.album_name = summary.album_name;
        self.dto.edition = summary.edition;
        self.dto.bit_depth = summary.bit_depth;
        self.dto.sampling_rate = summary.sample_rate;
        self.dto.thumbnail = summary.thumbnail;
        self.dto.reason = None;
        self.fingerprint = Some(fingerprint);
    }
}
