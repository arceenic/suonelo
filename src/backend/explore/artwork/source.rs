use super::Target;
use crate::{app::App, explore::cache};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub(super) async fn source_bytes(
    app: &App,
    target: &Target,
    cancel: &CancellationToken,
) -> Option<(Vec<u8>, Vec<String>)> {
    let start = Instant::now();
    let result = source_bytes_inner(app, target, cancel).await;
    app.explore_artwork
        .source_micros
        .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
    result
}

async fn source_bytes_inner(
    app: &App,
    target: &Target,
    cancel: &CancellationToken,
) -> Option<(Vec<u8>, Vec<String>)> {
    let storage = app.storage.clone();
    let url = target.url.clone();
    // Pre-1.0.13 globally URL-keyed data URIs remain readable for offline migration.
    let legacy = tokio::task::spawn_blocking(move || {
        let hashes = vec![
            cache::artwork_hash(&url, false),
            cache::artwork_hash(&url, true),
        ];
        cache::latest_legacy_artwork(&storage, &url).map(|data| (data, hashes))
    })
    .await
    .ok()
    .flatten();
    if let Some((data, hashes)) = legacy {
        if let Some((head, body)) = data.split_once(',')
            && matches!(
                head,
                "data:image/jpeg;base64"
                    | "data:image/png;base64"
                    | "data:image/gif;base64"
                    | "data:image/webp;base64"
            )
            && body.len()
                <= crate::media::explore_artwork::SourceClass::Hires
                    .limits()
                    .0
                    .div_ceil(3)
                    * 4
            && let Ok(bytes) = STANDARD.decode(body)
        {
            return Some((bytes, hashes));
        }
        let bytes = fetch_source(app, target, cancel).await?;
        return Some((bytes, hashes));
    }
    Some((fetch_source(app, target, cancel).await?, Vec::new()))
}

pub(super) async fn fetch_source(
    app: &App,
    target: &Target,
    cancel: &CancellationToken,
) -> Option<Vec<u8>> {
    let url = crate::net_url::parse_https_url(&target.url)?;
    let start = Instant::now();
    let result = tokio::select! { biased; _ = cancel.cancelled() => None,
    result = tokio::time::timeout(Duration::from_secs(10), app.media.fetch_image_bytes(url, target.class().limits().0)) => result.ok().flatten() };
    app.explore_artwork
        .fetch_micros
        .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
    result
}
