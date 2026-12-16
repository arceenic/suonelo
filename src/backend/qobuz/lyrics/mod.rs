mod lrc;

pub use lrc::parse_lrc;

use super::{
    Credentials, QobuzClient, QobuzError, ResolvedTrack, bounded_body, media_url, nonempty,
    serde_helpers::{FlexRawText, FlexU32, FlexVec},
    signed_params, u32_value,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::{fmt::Write, time::Duration};

const LRCLIB: &str = "https://lrclib.net/api/get";
const LYRICS_TIMEOUT: Duration = Duration::from_secs(12);
const LYRICS_LIMIT: usize = 1024 * 1024;
// Keep the adapter gated until an entitled Qobuz account verifies this endpoint.
const QOBUZ_LYRICS_VERIFIED: bool = false;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LyricsSource {
    Qobuz,
    Lrclib,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLine {
    pub start_ms: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lyrics {
    pub text: String,
    pub timed: bool,
    pub source: LyricsSource,
}

#[derive(Default, Deserialize)]
struct LrclibResponseWire {
    #[serde(default, rename = "syncedLyrics")]
    synced_lyrics: FlexRawText,
    #[serde(default, rename = "plainLyrics")]
    plain_lyrics: FlexRawText,
}

#[derive(Default, Deserialize)]
struct QobuzLyricLineWire {
    #[serde(default)]
    line: FlexRawText,
    #[serde(default)]
    start: FlexU32,
}

#[derive(Default, Deserialize)]
struct QobuzOriginalLyricsWire {
    #[serde(default, rename = "type")]
    kind: FlexRawText,
    #[serde(default)]
    lines: FlexVec<QobuzLyricLineWire>,
}

#[derive(Default, Deserialize)]
struct QobuzLyricsDocumentWire {
    #[serde(default)]
    original: Option<QobuzOriginalLyricsWire>,
}

impl QobuzClient {
    pub async fn resolve_lyrics(
        &self,
        track: &ResolvedTrack,
        credentials: &Credentials,
    ) -> Result<Option<Lyrics>, QobuzError> {
        if !QOBUZ_LYRICS_VERIFIED {
            return self.lrclib_lyrics(track).await;
        }
        let qobuz = self.qobuz_lyrics(track, credentials).await;
        if let Ok(Some(lyrics)) = qobuz {
            return Ok(Some(lyrics));
        }
        match self.lrclib_lyrics(track).await {
            Ok(Some(lyrics)) => Ok(Some(lyrics)),
            Ok(None) => qobuz,
            Err(error) => Err(error),
        }
    }

    async fn qobuz_lyrics(
        &self,
        track: &ResolvedTrack,
        credentials: &Credentials,
    ) -> Result<Option<Lyrics>, QobuzError> {
        if track.track["has_lyrics"].as_bool() == Some(false) {
            return Ok(None);
        }
        let signature = format!("tracklyricsUrltrack_id{}", track.id);
        let response = self
            .request(
                "track/lyricsUrl",
                || {
                    let mut params = signed_params(&signature, &credentials.app_secret);
                    params.extend([
                        ("track_id", track.id.clone()),
                        ("app_id", credentials.app_id.clone()),
                    ]);
                    params
                },
                credentials,
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error)
                if matches!(
                    error.status,
                    Some(StatusCode::NOT_FOUND | StatusCode::FORBIDDEN)
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.error),
        };
        let Some(url) = media_url(&response["lyrics_url"]) else {
            return Ok(None);
        };
        let response = self
            .public_client()?
            .get(url)
            .timeout(LYRICS_TIMEOUT)
            .send()
            .await
            .map_err(|_| lyrics_error("Could not download the Qobuz lyrics document."))?;
        if matches!(
            response.status(),
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ) {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(lyrics_error("Qobuz could not supply the lyrics document."));
        }
        let data = bounded_body(response, LYRICS_LIMIT).await?;
        let document = serde_json::from_slice::<QobuzLyricsDocumentWire>(&data)
            .map_err(|_| lyrics_error("Qobuz returned unreadable lyrics."))?;
        Ok(qobuz_document(document))
    }

    async fn lrclib_lyrics(&self, track: &ResolvedTrack) -> Result<Option<Lyrics>, QobuzError> {
        let Some(artist) = nonempty(&track.track["performer"]["name"])
            .or_else(|| nonempty(&track.album["artist"]["name"]))
        else {
            return Ok(None);
        };
        let Some(title) = nonempty(&track.track["title"]) else {
            return Ok(None);
        };
        let minimal = vec![
            ("artist_name", artist.to_owned()),
            ("track_name", title.to_owned()),
        ];
        let mut precise = minimal.clone();
        if let Some(album) = nonempty(&track.album["title"]) {
            precise.push(("album_name", album.to_owned()));
        }
        let duration = u32_value(&track.track["duration"]).or_else(|| {
            track.track["duration"]
                .as_f64()
                .filter(|duration| (1.0..86400.0).contains(duration))
                .map(|duration| duration as u32)
        });
        if let Some(duration) = duration.filter(|duration| *duration > 0) {
            precise.push(("duration", duration.to_string()));
        }
        let mut attempts = vec![precise];
        if attempts[0] != minimal {
            attempts.push(minimal);
        }
        let mut failure = None;
        for query in attempts {
            match self.lrclib_request(query).await {
                Ok(Some(lyrics)) => return Ok(Some(lyrics)),
                Ok(None) => {}
                Err(error) => failure = Some(error),
            }
        }
        failure.map_or(Ok(None), Err)
    }

    async fn lrclib_request(
        &self,
        query: Vec<(&str, String)>,
    ) -> Result<Option<Lyrics>, QobuzError> {
        let response = self
            .public_client()?
            .get(LRCLIB)
            .query(&query)
            .header("User-Agent", concat!("suonelo/", env!("CARGO_PKG_VERSION")))
            .timeout(LYRICS_TIMEOUT)
            .send()
            .await
            .map_err(|_| lyrics_error("Could not connect to LRCLIB."))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(lyrics_error("LRCLIB could not complete the lyrics lookup."));
        }
        let body = bounded_body(response, LYRICS_LIMIT).await?;
        let data = serde_json::from_slice::<LrclibResponseWire>(&body)
            .map_err(|_| lyrics_error("LRCLIB returned unreadable lyrics."))?;
        Ok(lyric_fields(data, LyricsSource::Lrclib))
    }
}

fn lyrics_error(message: &str) -> QobuzError {
    QobuzError::new("lyrics_lookup", message, true)
}

fn lyric_fields(wire: LrclibResponseWire, source: LyricsSource) -> Option<Lyrics> {
    if let Some(text) = wire.synced_lyrics.0 {
        return Some(Lyrics {
            text,
            timed: true,
            source,
        });
    }
    wire.plain_lyrics.0.map(|text| Lyrics {
        text,
        timed: false,
        source,
    })
}

fn qobuz_document(document: QobuzLyricsDocumentWire) -> Option<Lyrics> {
    let original = document.original?;
    let mut lines: Vec<(String, Option<u32>)> = original
        .lines
        .0
        .into_iter()
        .filter_map(|line| line.line.0.map(|text| (text, line.start.0)))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let synced = matches!(original.kind.0.as_deref(), Some("lsync" | "wsync"));
    let timed = synced && lines.iter().all(|(_, start)| start.is_some());
    let estimated: usize = lines.iter().map(|(l, _)| l.len() + 12).sum();
    let mut text = String::with_capacity(estimated);
    for (idx, (line, start)) in lines.drain(..).enumerate() {
        if idx > 0 {
            text.push('\n');
        }
        if timed && let Some(start) = start {
            let minutes = start / 60_000;
            let seconds = start / 1_000 % 60;
            let centiseconds = start / 10 % 100;
            let _ = write!(text, "[{minutes:02}:{seconds:02}.{centiseconds:02}]{line}");
        } else {
            text.push_str(&line);
        }
    }
    Some(Lyrics {
        text,
        timed,
        source: LyricsSource::Qobuz,
    })
}

#[cfg(test)]
mod tests;
