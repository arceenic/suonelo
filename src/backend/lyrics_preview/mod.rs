use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use serde::Serialize;

use crate::{
    app::App,
    error::{AppError, Result},
    media::metadata::read_local_lyrics,
    qobuz::{LyricsLine, parse_lrc},
    queue::TrackLyricsSource,
};

const MAX_CACHE_ENTRIES: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsPreviewDto {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub timed: bool,
    pub lines: Vec<LyricsLine>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<(u64, u64), LyricsPreviewDto>,
    order: VecDeque<(u64, u64)>,
}

#[derive(Default)]
pub struct LyricsPreviewCache {
    inner: Mutex<CacheState>,
}

impl LyricsPreviewCache {
    pub fn get(&self, job_id: u64, file_id: u64) -> Option<LyricsPreviewDto> {
        self.inner
            .lock()
            .expect("lyrics preview cache lock poisoned")
            .entries
            .get(&(job_id, file_id))
            .cloned()
    }

    pub fn insert(&self, job_id: u64, file_id: u64, preview: LyricsPreviewDto) {
        let mut guard = self
            .inner
            .lock()
            .expect("lyrics preview cache lock poisoned");
        let key = (job_id, file_id);
        if guard.entries.contains_key(&key) {
            if guard.order.back() != Some(&key) {
                if let Some(pos) = guard.order.iter().position(|existing| *existing == key) {
                    guard.order.remove(pos);
                }
                guard.order.push_back(key);
            }
        } else {
            if guard.entries.len() >= MAX_CACHE_ENTRIES
                && let Some(evicted) = guard.order.pop_front()
            {
                guard.entries.remove(&evicted);
            }
            guard.order.push_back(key);
        }
        guard.entries.insert(key, preview);
    }

    pub fn evict_file(&self, job_id: u64, file_id: u64) {
        let mut guard = self
            .inner
            .lock()
            .expect("lyrics preview cache lock poisoned");
        let key = (job_id, file_id);
        if guard.entries.remove(&key).is_some()
            && let Some(pos) = guard.order.iter().position(|existing| *existing == key)
        {
            guard.order.remove(pos);
        }
    }

    pub fn clear(&self) {
        let mut guard = self
            .inner
            .lock()
            .expect("lyrics preview cache lock poisoned");
        guard.entries.clear();
        guard.order.clear();
    }
}

pub fn read_local_preview(source: TrackLyricsSource) -> Result<LyricsPreviewDto> {
    let raw = read_local_lyrics(&source.audio_path, source.sidecar_path.as_deref())
        .map_err(|error| AppError::media(error, "lyrics"))?;
    let (timed, lines) = match raw {
        Some((text, _)) => parse_lrc(&text),
        None => (false, Vec::new()),
    };
    Ok(LyricsPreviewDto {
        track_id: source.track_id,
        title: source.title,
        artist: source.artist,
        timed,
        lines,
    })
}

pub async fn load_track_lyrics(
    app: &Arc<App>,
    cache: &LyricsPreviewCache,
    job_id: u64,
    file_id: u64,
) -> Result<LyricsPreviewDto> {
    if let Some(cached) = cache.get(job_id, file_id) {
        return Ok(cached);
    }
    let source = app.state().queue.track_lyrics_source(job_id, file_id)?;
    let preview = tokio::task::spawn_blocking(move || read_local_preview(source))
        .await
        .map_err(AppError::task)??;
    cache.insert(job_id, file_id, preview.clone());
    Ok(preview)
}

#[cfg(test)]
mod tests;
