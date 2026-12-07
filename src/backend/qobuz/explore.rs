use super::{
    Credentials, Params, QobuzClient, QobuzError, f64_value, nonempty,
    resources::{album_version, identity, thumbnail_source},
    search::{Kind, Row, row_including_undisplayable, sanitize_query},
    u32_value,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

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
        let joined = genres.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        params.push((genre_param, joined));
    }
    (endpoint, params)
}

pub(crate) fn validate_qobuz_artwork_url(raw: &str) -> Option<String> {
    let mut url = crate::net_url::parse_https_url(raw.trim())?;
    if !crate::net_url::is_qobuz_host(&url) {
        return None;
    }
    if url.query().is_some() {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "user_auth_token" | "auth_token" | "access_token" | "token"
                        | "app_secret" | "app_id" | "request_sig" | "request_ts"
                        | "credential" | "signature"
                )
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if kept.is_empty() {
            url.set_query(None);
        } else {
            url.query_pairs_mut().clear().extend_pairs(kept);
        }
    }
    Some(url.into())
}

pub(crate) fn strip_html(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(2048));
    let mut chars = raw.chars();
    let mut skip_end: Option<&'static str> = None;
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut tag = String::new();
            let mut closed = false;
            for tc in chars.by_ref() {
                if tc == '>' { closed = true; break; }
                if tag.len() < 32 { tag.push(tc.to_ascii_lowercase()); }
            }
            if !closed { break; }
            let name = tag.split_whitespace().next().unwrap_or("");
            if skip_end.is_some_and(|end| name == end) {
                skip_end = None;
            } else if skip_end.is_none() {
                match name {
                    "script" => skip_end = Some("/script"),
                    "style" => skip_end = Some("/style"),
                    "br" | "br/" | "/p" | "p" | "/div" | "/li" if !out.ends_with(' ') => out.push(' '),
                    _ => {}
                }
            }
            continue;
        }
        if skip_end.is_none() && (!ch.is_control() || matches!(ch, '\n' | '\r' | '\t')) {
            out.push(if ch.is_control() { ' ' } else { ch });
        }
    }
    let decoded = out
        .replace("&nbsp;", " ").replace("&amp;", "&").replace("&lt;", "<")
        .replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'");
    let collapsed: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    let clamped: String = collapsed.chars().take(2000).collect();
    let trimmed = clamped.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn clean_text(value: &Value) -> Option<String> {
    nonempty(value).and_then(sanitize_query)
}

fn playlist_artwork_fields(value: &Value, fields: &[&str]) -> Option<String> {
    for &field in fields {
        if let Some(arr) = value[field].as_array() {
            if let Some(url) = arr.iter().filter_map(Value::as_str).find_map(validate_qobuz_artwork_url) {
                return Some(url);
            }
        } else if let Some(url) = value[field].as_str().and_then(validate_qobuz_artwork_url) {
            return Some(url);
        }
    }
    thumbnail_source(value).and_then(|s| validate_qobuz_artwork_url(&s))
}

fn playlist_hires_artwork(value: &Value) -> Option<String> {
    playlist_artwork_fields(
        value,
        &["image_rectangle", "images", "images300", "image_rectangle_mini", "images150"],
    )
}

fn album_hires_artwork(value: &Value) -> Option<String> {
    let image = value.get("image").or_else(|| value.get("picture"))?;
    ["large", "medium", "small", "thumbnail"]
        .into_iter()
        .filter_map(|key| image.get(key))
        .chain(std::iter::once(image))
        .filter_map(Value::as_str)
        .find_map(validate_qobuz_artwork_url)
}

fn parse_album_item_inner(value: &Value, allow_undisplayable: bool) -> Option<ExploreItem> {
    if !allow_undisplayable && value["displayable"].as_bool() == Some(false) { return None; }
    let award = value["awards"].as_array().and_then(|awards| {
        awards.iter().find_map(|e| clean_text(&e["name"]).or_else(|| clean_text(&e["award"]["name"])).or_else(|| clean_text(e)))
    });
    let artwork = album_hires_artwork(value)
        .or_else(|| thumbnail_source(value).and_then(|s| validate_qobuz_artwork_url(&s)));
    let detail_artwork = artwork.clone();
    Some(ExploreItem {
        id: identity(&value["id"])?, kind: ExploreItemKind::Album, title: clean_text(&value["title"])?,
        byline: clean_text(&value["artist"]["name"]), date: clean_text(&value["release_date_original"]),
        edition: album_version(value), award, genre_id: u32_value(&value["genre"]["id"]),
        genre: clean_text(&value["genre"]["name"]), track_count: u32_value(&value["tracks_count"]),
        duration: u32_value(&value["duration"]), bit_depth: u32_value(&value["maximum_bit_depth"]),
        sample_rate: f64_value(&value["maximum_sampling_rate"]), hires: value["hires"].as_bool(),
        explicit: value["parental_warning"].as_bool(), streamable: value["streamable"].as_bool(),
        description: nonempty(&value["description"]).and_then(strip_html),
        artwork,
        detail_artwork,
    })
}

fn parse_album_item(value: &Value) -> Option<ExploreItem> {
    parse_album_item_inner(value, false)
}

fn parse_playlist_item(value: &Value) -> Option<ExploreItem> {
    let first_genre = value["genres"].as_array().and_then(|g| g.first());
    let artwork = playlist_hires_artwork(value);
    let detail_artwork = artwork.clone();
    Some(ExploreItem {
        id: identity(&value["id"])?, kind: ExploreItemKind::Playlist,
        title: clean_text(&value["name"]).or_else(|| clean_text(&value["title"]))?,
        byline: clean_text(&value["owner"]["name"]), date: None, edition: None, award: None,
        genre_id: u32_value(&value["genre"]["id"]).or_else(|| first_genre.and_then(|g| u32_value(&g["id"]))),
        genre: clean_text(&value["genre"]["name"]).or_else(|| first_genre.and_then(|g| clean_text(&g["name"]))),
        track_count: u32_value(&value["tracks_count"]), duration: u32_value(&value["duration"]),
        bit_depth: None, sample_rate: None, hires: None, explicit: None, streamable: None,
        description: nonempty(&value["description"]).and_then(strip_html),
        detail_artwork,
        artwork,
    })
}

fn parse_featured_page(response: &Value, category: ExploreCategory) -> Result<ExplorePage, QobuzError> {
    let group_key = if category == ExploreCategory::Playlists { "playlists" } else { "albums" };
    let container = &response[group_key];
    let items_json = container["items"]
        .as_array()
        .ok_or_else(|| QobuzError::invalid_response("Qobuz omitted featured catalog items."))?;
    let raw_count = items_json.len();
    let total = container["total"].as_u64().and_then(|n| usize::try_from(n).ok());
    let items = items_json
        .iter()
        .filter_map(|e| if category == ExploreCategory::Playlists { parse_playlist_item(e) } else { parse_album_item(e) })
        .collect();
    Ok(ExplorePage { items, total, raw_count })
}

pub(crate) fn parse_playlist_detail(
    response: &Value,
) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
    let item = parse_playlist_item(response)
        .ok_or_else(|| QobuzError::invalid_response("Qobuz did not return the requested playlist."))?;
    let total = response["tracks"]["total"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .or_else(|| item.track_count.map(|c| c as usize));
    let items_json = response["tracks"]["items"].as_array();
    let raw_count = items_json.map_or(0, Vec::len);
    let tracks = items_json
        .map(|items| items.iter().filter_map(|e| row_including_undisplayable(Kind::Track, e, None)).collect())
        .unwrap_or_default();
    Ok((item, tracks, total, raw_count))
}

pub(crate) fn parse_album_detail(
    response: &Value,
) -> Result<(ExploreItem, Vec<Row>, Option<usize>, usize), QobuzError> {
    let item = parse_album_item_inner(response, true)
        .ok_or_else(|| QobuzError::invalid_response("Qobuz did not return the requested release."))?;
    let parent = row_including_undisplayable(Kind::Album, response, None).map(Arc::new);
    let total = response["tracks"]["total"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .or_else(|| item.track_count.map(|c| c as usize));
    let items_json = response["tracks"]["items"].as_array();
    let raw_count = items_json.map_or(0, Vec::len);
    let tracks = items_json
        .map(|items| {
            items
                .iter()
                .filter_map(|e| row_including_undisplayable(Kind::Track, e, parent.clone()))
                .collect()
        })
        .unwrap_or_default();
    Ok((item, tracks, total, raw_count))
}

impl QobuzClient {
    pub async fn fetch_explore_page(
        &self,
        category: ExploreCategory,
        genres: &[u32],
        offset: usize,
        account: &Credentials,
    ) -> Result<ExplorePage, QobuzError> {
        let (endpoint, mut params) = build_explore_params(category, genres, EXPLORE_PAGE_SIZE, offset);
        let fallback_params = |p: &mut Params| {
            if let Some(pair) = p.iter_mut().find(|(k, _)| *k == "type") {
                pair.1 = "new-releases".to_owned();
            }
        };
        match self.metadata(endpoint, params.clone(), account).await {
            Ok(response) => {
                let page = parse_featured_page(&response, category)?;
                if category == ExploreCategory::NewReleases && page.items.is_empty() && offset == 0 {
                    fallback_params(&mut params);
                    if let Ok(fallback) = self.metadata(endpoint, params, account).await {
                        return parse_featured_page(&fallback, category);
                    }
                }
                Ok(page)
            }
            Err(error) if category == ExploreCategory::NewReleases
                && matches!(error.code, "qobuz_request" | "resource_unavailable" | "invalid_response") =>
            {
                fallback_params(&mut params);
                let fallback = self.metadata(endpoint, params, account).await?;
                parse_featured_page(&fallback, category)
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
        parse_playlist_detail(&self.metadata("playlist/get", params, account).await?)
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
        parse_album_detail(&self.metadata("album/get", params, account).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_exact_endpoints_and_genre_params_for_all_categories() {
        let cases = [
            (ExploreCategory::NewReleases, "album/getFeatured", "new-releases-full", "genre_id"),
            (ExploreCategory::Playlists, "playlist/getFeatured", "editor-picks", "genre_ids"),
            (ExploreCategory::Essentials, "album/getFeatured", "ideal-discography", "genre_id"),
            (ExploreCategory::TopAlbums, "album/getFeatured", "best-sellers", "genre_id"),
            (ExploreCategory::Awards, "album/getFeatured", "press-awards", "genre_id"),
        ];
        for (cat, expected_ep, expected_type, expected_genre_key) in cases {
            let (ep, params) = build_explore_params(cat, &[], 24, 0);
            assert_eq!(ep, expected_ep);
            assert!(params.contains(&("type", expected_type.to_owned())));
            assert!(!params.iter().any(|(k, _)| *k == expected_genre_key));

            let (ep2, params2) = build_explore_params(cat, &[80, 112], 24, 24);
            assert_eq!(ep2, expected_ep);
            assert!(params2.contains(&(expected_genre_key, "80,112".to_owned())));
            assert!(params2.contains(&("offset", "24".to_owned())));
        }
    }

    #[test]
    fn parses_albums_playlists_strips_html_and_validates_artwork_urls() {
        let album_resp = json!({
            "albums": {
                "total": 1,
                "items": [{
                    "id": "abc123", "title": "Blue Train", "version": "Remastered",
                    "artist": {"id": 10, "name": "John Coltrane"}, "genre": {"id": 80, "name": "Jazz"},
                    "awards": [{"name": "Qobuzissime"}], "tracks_count": 5, "duration": 2520,
                    "maximum_bit_depth": 24, "maximum_sampling_rate": 192.0, "hires": true,
                    "parental_warning": false, "streamable": true, "release_date_original": "1957-09-15",
                    "description": "<p>Classic <b>hard bop</b>&nbsp;session.<script>alert(1)</script></p>",
                    "image": {"large": "https://static.qobuz.com/images/covers/abc.jpg?user_auth_token=secret&size=600"}
                }]
            }
        });
        let page = parse_featured_page(&album_resp, ExploreCategory::Awards).unwrap();
        let a = &page.items[0];
        assert_eq!(a.kind, ExploreItemKind::Album);
        assert_eq!(a.award.as_deref(), Some("Qobuzissime"));
        assert_eq!(a.edition.as_deref(), Some("(Remastered)"));
        assert_eq!(a.description.as_deref(), Some("Classic hard bop session."));
        assert_eq!(a.artwork.as_deref(), Some("https://static.qobuz.com/images/covers/abc.jpg?size=600"));

        let playlist_resp = json!({
            "playlists": {
                "total": 2,
                "items": [
                    {
                        "id": 98765, "name": "Late Night Jazz", "owner": {"name": "Qobuz Editorial"},
                        "genres": [{"id": 80, "name": "Jazz"}], "tracks_count": 30, "duration": 7200,
                        "description": "<div>Smooth <i>evening</i> picks &amp; ballads.</div>",
                        "image_rectangle": ["https://static.qobuz.com/img/rect-hires.jpg?token=leak"],
                        "image_rectangle_mini": ["https://static.qobuz.com/img/rect-mini.jpg?token=leak"]
                    },
                    {
                        "id": 98766, "name": "Evil Art",
                        "images300": ["http://static.qobuz.com/insecure.jpg"],
                        "images150": ["https://evil.example.com/phish.jpg"]
                    }
                ]
            }
        });
        let pl_page = parse_featured_page(&playlist_resp, ExploreCategory::Playlists).unwrap();
        assert_eq!(pl_page.items[0].kind, ExploreItemKind::Playlist);
        assert_eq!(pl_page.items[0].genre.as_deref(), Some("Jazz"));
        assert_eq!(pl_page.items[0].description.as_deref(), Some("Smooth evening picks & ballads."));
        assert_eq!(pl_page.items[0].artwork.as_deref(), Some("https://static.qobuz.com/img/rect-hires.jpg"));
        assert_eq!(pl_page.items[0].detail_artwork.as_deref(), Some("https://static.qobuz.com/img/rect-hires.jpg"));
        let mini_only = json!({
            "id": 98767, "name": "Fallback Playlist",
            "image_rectangle_mini": ["https://static.qobuz.com/img/rect-mini.jpg?token=leak"]
        });
        let mini_item = parse_playlist_item(&mini_only).unwrap();
        assert_eq!(mini_item.artwork.as_deref(), Some("https://static.qobuz.com/img/rect-mini.jpg"));
        assert_eq!(mini_item.detail_artwork, mini_item.artwork);
        assert!(pl_page.items[1].artwork.is_none());
        assert!(validate_qobuz_artwork_url("https://user:pass@static.qobuz.com/a.jpg").is_none());
        assert!(validate_qobuz_artwork_url("https://notqobuz.com/a.jpg").is_none());
        assert!(validate_qobuz_artwork_url("http://static.qobuz.com/a.jpg").is_none());

        let compilation_resp = json!({
            "id": "nowxmas01", "title": "NOW That's What I Call Christmas",
            "artist": {"id": 145383, "name": "Various Artists"},
            "tracks_count": 2, "displayable": true, "streamable": true,
            "tracks": {
                "total": 2,
                "items": [
                    {"id": 1001, "title": "Last Christmas", "track_number": 1, "displayable": false, "streamable": true},
                    {"id": 1002, "title": "White Christmas", "track_number": 2, "displayable": false, "streamable": false}
                ]
            }
        });
        let (comp_item, comp_tracks, comp_total, comp_raw) = parse_album_detail(&compilation_resp).unwrap();
        assert_eq!(comp_item.title, "NOW That's What I Call Christmas");
        assert_eq!(comp_total, Some(2));
        assert_eq!(comp_raw, 2);
        assert_eq!(comp_tracks.len(), 2);
        assert_eq!(comp_tracks[0].title, "Last Christmas");
        assert_eq!(comp_tracks[1].streamable, Some(false));
    }
}
