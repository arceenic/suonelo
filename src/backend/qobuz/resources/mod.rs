mod editions;
mod paginated;
mod resolve;

#[cfg(test)]
use editions::{best_artist_editions, is_album_release};

use super::{QobuzError, nonempty, safe_reason, u32_value};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

const PAGE_SIZE: usize = 200;
const CATALOG_LIMIT: usize = 100_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Album,
    Track,
    Playlist,
    Artist,
    Label,
}

impl ResourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Album => "album",
            Self::Track => "track",
            Self::Playlist => "playlist",
            Self::Artist => "artist",
            Self::Label => "label",
        }
    }

    fn endpoint(self) -> (&'static str, &'static str) {
        match self {
            Self::Album => ("album/get", "album_id"),
            Self::Track => ("track/get", "track_id"),
            Self::Playlist => ("playlist/get", "playlist_id"),
            Self::Artist => ("artist/get", "artist_id"),
            Self::Label => ("label/get", "label_id"),
        }
    }

    fn from_path(value: &str) -> Option<Self> {
        match value {
            "album" => Some(Self::Album),
            "track" => Some(Self::Track),
            "playlist" | "playlists" => Some(Self::Playlist),
            "artist" | "interpreter" => Some(Self::Artist),
            "label" => Some(Self::Label),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct ResourceKey {
    pub kind: ResourceKind,
    pub id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CanonicalResource {
    pub key: ResourceKey,
    pub original_url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BookmarkSummary {
    pub title: String,
    pub album_artist: Option<String>,
    pub album_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    pub bit_depth: Option<u32>,
    pub sample_rate: Option<f64>,
    #[serde(skip)]
    pub thumbnail_url: Option<String>,
    pub thumbnail: Option<Arc<str>>,
    #[serde(skip)]
    pub activity: Option<crate::search::activity::Credit>,
}

#[derive(Clone)]
pub struct ResolvedTrack {
    pub id: String,
    pub title: String,
    pub album_id: String,
    pub disc: u32,
    pub number: u32,
    pub track: Value,
    pub album: Arc<Value>,
    pub unavailable: Option<QobuzError>,
}

impl ResolvedTrack {
    pub fn album_title(&self) -> Option<String> {
        nonempty(&self.album["title"]).map(str::to_owned)
    }

    pub fn album_artist(&self) -> Option<String> {
        nonempty(&self.album["artist"]["name"]).map(str::to_owned)
    }

    pub fn album_total_tracks(&self) -> Option<usize> {
        self.album["tracks_count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| *count > 0)
    }
}

#[derive(Clone)]
pub struct ResolvedResource {
    pub title: String,
    pub edition: Option<String>,
    pub tracks: Vec<ResolvedTrack>,
    pub thumbnail_url: Option<String>,
    pub thumbnail: Option<Arc<str>>,
}

fn raw_album_version(album: &Value) -> Option<&str> {
    nonempty(&album["version"])
        .map(|v| {
            v.strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .map(str::trim)
                .unwrap_or(v)
        })
        .filter(|v| !v.is_empty())
}

pub fn album_version(album: &Value) -> Option<String> {
    raw_album_version(album).map(|version| format!("({version})"))
}

pub fn format_album_title(album: &Value) -> Option<String> {
    let title = nonempty(&album["title"])?;
    let mut formatted = title.to_owned();
    if let Some(raw) = raw_album_version(album)
        && !formatted.to_lowercase().contains(&raw.to_lowercase())
    {
        formatted.push_str(" (");
        formatted.push_str(raw);
        formatted.push(')');
    }
    Some(formatted)
}

pub fn normalize_link(raw: &str) -> Result<CanonicalResource, QobuzError> {
    let original = raw.trim();
    let invalid = || {
        QobuzError::new(
            "invalid_url",
            "Enter an HTTPS Qobuz album, track, playlist, artist, or label link.",
            false,
        )
    };
    if original.len() > 4096
        || original
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let url = crate::net_url::parse_https_url(original).ok_or_else(invalid)?;
    if url.port().is_some()
        || !matches!(
            url.host_str(),
            Some("qobuz.com" | "www.qobuz.com" | "play.qobuz.com" | "open.qobuz.com")
        )
    {
        return Err(invalid());
    }
    let segments: Vec<_> = url
        .path_segments()
        .ok_or_else(invalid)?
        .filter(|part| !part.is_empty())
        .collect();
    let (index, kind) = segments
        .iter()
        .take(2)
        .enumerate()
        .find_map(|(index, segment)| ResourceKind::from_path(segment).map(|kind| (index, kind)))
        .ok_or_else(invalid)?;
    if !(1..=2).contains(&(segments.len() - index - 1)) {
        return Err(invalid());
    }
    let id = segments
        .last()
        .copied()
        .filter(|id| valid_id(id))
        .ok_or_else(invalid)?;
    Ok(CanonicalResource {
        key: ResourceKey {
            kind,
            id: id.to_owned(),
        },
        original_url: original.to_owned(),
    })
}

pub(super) fn thumbnail_source(value: &Value) -> Option<String> {
    let image = value.get("image").or_else(|| value.get("picture"))?;
    ["small", "thumbnail", "medium", "large"]
        .into_iter()
        .filter_map(|key| image.get(key))
        .chain(std::iter::once(image))
        .filter_map(Value::as_str)
        .find_map(|text| crate::net_url::parse_https_url(text).map(|url| url.to_string()))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn identity(value: &Value) -> Option<String> {
    if let Some(id) = value.as_u64() {
        return (id > 0).then(|| id.to_string());
    }
    nonempty(value)
        .filter(|id| *id != "0" && valid_id(id))
        .map(str::to_owned)
}

fn resource_title(key: &ResourceKey, value: &Value) -> String {
    nonempty(&value["title"])
        .or_else(|| nonempty(&value["name"]))
        .or_else(|| nonempty(&value[key.kind.as_str()]["name"]))
        .or_else(|| nonempty(&value["artist"]["name"]))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Qobuz {} {}", key.kind.as_str(), key.id))
}

fn unavailable(value: &Value) -> Option<QobuzError> {
    (value["streamable"].as_bool() == Some(false)).then(|| {
        let reason = ["streamable_reason", "availability_reason", "reason", "message"]
            .iter()
            .find_map(|field| {
                nonempty(&value[field]).and_then(|reason| safe_reason(reason, None))
            });
        let default = "Qobuz reports that this resource is unavailable for streaming under the current account.";
        let message = reason.map(|reason| format!("{default} Qobuz reported: {reason}"));
        QobuzError::new(
            "resource_unavailable",
            message.as_deref().unwrap_or(default),
            false,
        )
    })
}

fn unavailable_for_account(value: &Value, preview_only: bool) -> Option<QobuzError> {
    // Catalog availability describes full streams. A preview still requires a
    // signed MP3 offer for this track at transfer time.
    if preview_only {
        None
    } else {
        unavailable(value)
    }
}

fn resolved_track(
    mut track: Value,
    album: Arc<Value>,
    failure: Option<QobuzError>,
    preview_only: bool,
) -> ResolvedTrack {
    let id = identity(&track["id"]);
    let unavailable = failure
        .or_else(|| unavailable_for_account(&track, preview_only))
        .or_else(|| {
            id.is_none().then(|| {
                QobuzError::new(
                    "resource_unavailable",
                    "Qobuz did not identify this track.",
                    false,
                )
            })
        });
    let mut title = nonempty(&track["title"])
        .unwrap_or("Unavailable track")
        .to_owned();
    if let Some(version) = nonempty(&track["version"]).filter(|version| !title.contains(version)) {
        title.push_str(" (");
        title.push_str(version);
        title.push(')');
    }
    let album_id = identity(&album["id"]).unwrap_or_default();
    let disc = u32_value(&track["media_number"])
        .filter(|disc| *disc > 0)
        .unwrap_or(1);
    let number = u32_value(&track["track_number"]).unwrap_or_default();
    if let Some(track) = track.as_object_mut() {
        track.remove("album");
    }
    ResolvedTrack {
        id: id.unwrap_or_default(),
        title,
        album_id,
        disc,
        number,
        track,
        album,
        unavailable,
    }
}

#[cfg(test)]
mod tests;
