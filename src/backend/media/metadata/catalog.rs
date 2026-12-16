use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{MetadataField, OutputOptions, STANDARD, enabled, metadata_catalog};
use crate::qobuz::ResolvedTrack;

const MAX_CUSTOM_TAGS: usize = 64;
const MAX_CUSTOM_TAG_VALUES: usize = 64;
const MAX_CUSTOM_VALUE_LEN: usize = 16_384;
const MAX_CUSTOM_TOTAL_BYTES: usize = 256 * 1024;
const MAX_CUSTOM_KEY_LEN: usize = 240;

pub(in crate::media) fn text_at<'a>(value: &'a Value, path: &str) -> Option<&'a str> {
    value
        .pointer(path)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn value_at(value: &Value, path: &str) -> Option<String> {
    match value.pointer(path)? {
        Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn first_value(sources: &[(&Value, &str)]) -> Vec<String> {
    sources
        .iter()
        .find_map(|(value, path)| value_at(value, path))
        .into_iter()
        .collect()
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values
        .into_iter()
        .filter(|value| seen.insert(value.clone()))
        .collect()
}

fn roles(track: &Value, wanted: &[&str]) -> Vec<String> {
    let names = text_at(track, "/performers")
        .unwrap_or_default()
        .split(" - ")
        .filter_map(|credit| {
            let (name, roles) = credit.split_once(',')?;
            roles
                .split(',')
                .any(|role| {
                    let role = role.trim().to_ascii_lowercase().replace(' ', "");
                    wanted.contains(&role.as_str())
                })
                .then(|| name.trim().to_owned())
                .filter(|name| !name.is_empty())
        })
        .collect();
    dedupe(names)
}

pub(in crate::media) fn artists(track: &ResolvedTrack) -> Vec<String> {
    let mut main = roles(&track.track, &["mainartist", "performer"]);
    if main.is_empty() {
        main = first_value(&[
            (&track.track, "/performer/name"),
            (&track.track, "/artist/name"),
            (&track.album, "/artist/name"),
        ]);
    }
    main.extend(roles(&track.track, &["featuredartist"]));
    dedupe(main)
}

pub(in crate::media) fn genres(album: &Value) -> Vec<String> {
    let values = album
        .get("genres_list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(|genre| genre.split(['→', '/']))
        .map(str::trim)
        .filter(|genre| !genre.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if values.is_empty() {
        first_value(&[(album, "/genre/name")])
    } else {
        dedupe(values)
    }
}

pub(super) fn standard_values(track: &ResolvedTrack) -> BTreeMap<&'static str, Vec<String>> {
    let raw = &track.track;
    let album = &*track.album;
    let composers = roles(
        raw,
        &[
            "composer",
            "composerlyricist",
            "lyricist",
            "writer",
            "author",
        ],
    );
    let copyright = first_value(&[(raw, "/copyright"), (album, "/copyright")])
        .into_iter()
        .map(|value| value.replace("(P)", "℗").replace("(C)", "©"))
        .collect();
    BTreeMap::from([
        ("title", vec![track.title.clone()]),
        ("artist", artists(track)),
        ("albumArtist", first_value(&[(album, "/artist/name")])),
        (
            "album",
            crate::qobuz::format_album_title(album)
                .into_iter()
                .collect(),
        ),
        (
            "description",
            first_value(&[(raw, "/description"), (album, "/description")]),
        ),
        (
            "trackNumber",
            (track.number > 0)
                .then(|| track.number.to_string())
                .into_iter()
                .collect(),
        ),
        ("trackTotal", first_value(&[(album, "/tracks_count")])),
        ("discNumber", vec![track.disc.to_string()]),
        ("discTotal", first_value(&[(album, "/media_count")])),
        (
            "releaseDate",
            first_value(&[
                (album, "/release_date_original"),
                (album, "/release_date_download"),
            ]),
        ),
        ("genre", genres(album)),
        ("label", first_value(&[(album, "/label/name")])),
        ("isrc", first_value(&[(raw, "/isrc")])),
        ("barcode", first_value(&[(album, "/upc")])),
        ("copyright", copyright),
        (
            "composer",
            if composers.is_empty() {
                first_value(&[(raw, "/composer/name")])
            } else {
                composers
            },
        ),
        ("producer", roles(raw, &["producer", "co-producer"])),
        ("credits", first_value(&[(raw, "/performers")])),
        ("qobuzAlbumId", vec![track.album_id.clone()]),
        ("qobuzTrackId", vec![track.id.clone()]),
        ("releaseType", first_value(&[(album, "/release_type")])),
    ])
}

fn replaygain(track: &Value) -> impl Iterator<Item = (&'static str, String)> {
    [
        (
            "REPLAYGAIN_TRACK_GAIN",
            "/audio_info/replaygain_track_gain",
            2,
            " dB",
        ),
        (
            "REPLAYGAIN_TRACK_PEAK",
            "/audio_info/replaygain_track_peak",
            6,
            "",
        ),
    ]
    .into_iter()
    .filter_map(|(key, path, precision, suffix)| {
        let value = value_at(track, path)?.parse::<f64>().ok()?;
        value
            .is_finite()
            .then(|| (key, format!("{value:.precision$}{suffix}")))
    })
}

fn internal_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "credential",
        "signature",
        "url",
        "authorization",
        "session",
        "stream",
        "user_id",
        "app_id",
    ]
    .iter()
    .any(|part| key.contains(part))
        || [
            "image",
            "images",
            "goodies",
            "tracks",
            "albums",
            "restrictions",
            "purchasable",
            "sampleable",
            "streamable",
            "downloadable",
            "album",
            "user",
            "account",
        ]
        .contains(&key.as_str())
}

fn is_valid_vorbis_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_CUSTOM_KEY_LEN
        && key
            .bytes()
            .all(|byte| (0x20..=0x7d).contains(&byte) && byte != b'=')
}

fn safe_leaf(value: &Value) -> bool {
    match value {
        Value::String(text) => {
            !text.trim().is_empty() && text.len() <= MAX_CUSTOM_VALUE_LEN && !text.contains("://")
        }
        Value::Number(_) | Value::Bool(_) => true,
        Value::Array(items) => {
            !items.is_empty()
                && items.len() <= MAX_CUSTOM_TAG_VALUES
                && items.iter().all(|item| !item.is_array() && safe_leaf(item))
        }
        _ => false,
    }
}

fn discover<'a>(
    value: &'a Value,
    path: &str,
    depth: usize,
    output: &mut BTreeMap<String, &'a Value>,
) {
    if depth >= 6 || output.len() >= 256 {
        return;
    }
    if let Some(object) = value.as_object() {
        for (key, value) in object.iter().filter(|(key, _)| !internal_key(key)) {
            if output.len() >= 256 {
                break;
            }
            let key = key.replace('~', "~0").replace('/', "~1");
            if key.len() > 80 || !is_valid_vorbis_key(&key) {
                continue;
            }
            let path = format!("{path}/{key}");
            if path.len() > MAX_CUSTOM_KEY_LEN {
                continue;
            }
            if safe_leaf(value) {
                output.insert(path, value);
            } else if value.is_object() {
                discover(value, &path, depth + 1, output);
            } else if let Some(items) = value
                .as_array()
                .filter(|items| items.len() <= MAX_CUSTOM_TAG_VALUES)
            {
                // Array members are collected by index so embedded metadata still has a canonical JSON pointer.
                for (index, item) in items.iter().enumerate() {
                    if item.is_object() {
                        discover(item, &format!("{path}/{index}"), depth + 1, output);
                    }
                }
            }
        }
    }
}

fn dynamic(track: &ResolvedTrack) -> BTreeMap<String, &Value> {
    let mut fields = BTreeMap::new();
    discover(&track.track, "track", 0, &mut fields);
    discover(&track.album, "album", 0, &mut fields);
    fields
}

pub(in crate::media) fn catalog_track(track: &ResolvedTrack) -> Vec<MetadataField> {
    let mut known = metadata_catalog();
    let values = standard_values(track);
    for field in &mut known {
        field.available = Some(if field.id == "replaygain" {
            replaygain(&track.track).next().is_some()
        } else {
            values
                .get(field.id.as_str())
                .is_some_and(|value| !value.is_empty())
        });
    }
    known.extend(dynamic(track).into_iter().map(|(id, value)| MetadataField {
        description: format!("Qobuz JSON pointer {id} · FLAC QOBUZ:{id} · ID3 TXXX QOBUZ:{id}"),
        label: friendly_label(&id),
        default_enabled: false,
        eligible: true,
        value_type: match value {
            Value::Array(_) => "list",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            _ => "text",
        },
        source: if id.starts_with("album/") {
            "Qobuz album"
        } else {
            "Qobuz track"
        },
        available: Some(true),
        group: Some(if id.starts_with("album/") {
            "album"
        } else {
            "track"
        }),
        raw_path: Some(id.clone()),
        export_tag: Some(format!("QOBUZ:{id}")),
        id,
    }));
    known
}

fn friendly_label(path: &str) -> String {
    path.split('/')
        .skip(1)
        .map(|segment| {
            let decoded = segment.replace("~1", "/").replace("~0", "~");
            decoded
                .split('_')
                .filter(|word| !word.is_empty())
                .map(|word| match word.to_ascii_lowercase().as_str() {
                    "id" | "ids" | "isrc" | "upc" | "ean" | "bpm" | "url" => {
                        word.to_ascii_uppercase()
                    }
                    "replaygain" => "ReplayGain".into(),
                    _ => {
                        let mut characters = word.chars();
                        match characters.next() {
                            Some(first) => first.to_uppercase().chain(characters).collect(),
                            None => String::new(),
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

fn sanitize_custom_value(raw: &str) -> Option<String> {
    let mut cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0' && (!c.is_control() || matches!(c, '\n' | '\t')))
        .collect();
    if cleaned.len() > MAX_CUSTOM_VALUE_LEN {
        let boundary = cleaned.floor_char_boundary(MAX_CUSTOM_VALUE_LEN);
        cleaned.truncate(boundary);
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == cleaned.len() {
        Some(cleaned)
    } else {
        Some(trimmed.to_owned())
    }
}

pub(super) fn custom_tags(
    track: &ResolvedTrack,
    options: &OutputOptions,
) -> BTreeMap<String, Vec<String>> {
    let mut tags = BTreeMap::new();
    let mut total_bytes = 0_usize;
    let encode = |value: &Value| {
        let raw = value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string());
        sanitize_custom_value(&raw)
    };
    for (id, value) in dynamic(track)
        .into_iter()
        .filter(|(id, _)| options.tags.get(id) == Some(&true))
    {
        if tags.len() >= MAX_CUSTOM_TAGS || total_bytes >= MAX_CUSTOM_TOTAL_BYTES {
            break;
        }
        let export_key = format!("QOBUZ:{id}");
        if !is_valid_vorbis_key(&export_key) {
            continue;
        }
        let values: Vec<String> = value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .take(MAX_CUSTOM_TAG_VALUES)
                    .filter_map(encode)
                    .collect()
            })
            .unwrap_or_else(|| encode(value).into_iter().collect());
        if values.is_empty() {
            continue;
        }
        let entry_bytes: usize = export_key.len() + values.iter().map(String::len).sum::<usize>();
        if total_bytes.saturating_add(entry_bytes) > MAX_CUSTOM_TOTAL_BYTES {
            break;
        }
        total_bytes += entry_bytes;
        tags.insert(export_key, values);
    }
    if options.tags.get("replaygain").copied().unwrap_or(false) {
        tags.extend(replaygain(&track.track).map(|(key, value)| (key.to_owned(), vec![value])));
    }
    tags
}

pub(super) fn filter_enabled_standard(
    track: &ResolvedTrack,
    options: &OutputOptions,
) -> BTreeMap<&'static str, Vec<String>> {
    let mut values = standard_values(track);
    values.retain(|id, values| {
        !values.is_empty()
            && STANDARD
                .iter()
                .any(|field| field.id == *id && enabled(options, field))
    });
    values
}
