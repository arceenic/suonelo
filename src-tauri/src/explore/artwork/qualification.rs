use super::{artwork, diagnostics};
use crate::{
    app::App,
    explore::cache,
    qobuz::{
        Credentials,
        explore::{ExploreCategory, ExploreItemKind},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::time::{Duration, Instant};

/// Real request deduplication/CPU queue/SQLite publication, separate from codec timing.
pub(crate) async fn measure(bytes: Vec<u8>) -> serde_json::Value {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_path_buf()).unwrap();
    let uri = format!("data:image/png;base64,{}", STANDARD.encode(&bytes));
    let mut items = Vec::new();
    for index in 0..4 {
        let mut item =
            crate::explore::tests::sample_album(&format!("{index}"), "Offline service integration");
        item.kind = ExploreItemKind::Playlist;
        item.artwork = Some(format!(
            "https://static.qobuz.com/qualification-{index}.png"
        ));
        item.detail_artwork = item.artwork.clone();
        cache::save_artwork(&app.storage, item.artwork.as_deref().unwrap(), true, &uri);
        items.push(item);
    }
    cache::save_feed(
        &app.storage,
        "qualification",
        &cache::CachedFeedRecord {
            category: ExploreCategory::Playlists,
            genres: vec![],
            items: items.clone(),
            total: Some(4),
            next_offset: 4,
            has_more: false,
        },
    );
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.fingerprint = Some("qualification".into());
        state.explore.store_feed(
            ExploreCategory::Playlists,
            vec![],
            items,
            Some(4),
            4,
            false,
            Instant::now(),
        );
    }
    let start = Instant::now();
    let descriptors = futures_util::future::join_all(
        (0..4).map(|index| artwork(&app, ExploreItemKind::Playlist, format!("{index}"), false)),
    )
    .await;
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    let descriptors = descriptors
        .into_iter()
        .map(|result| result.unwrap().unwrap())
        .collect::<Vec<_>>();
    let cold = serde_json::to_value(diagnostics::snapshot(&app).await.unwrap()).unwrap();
    let start = Instant::now();
    for index in 0..4 {
        assert!(
            artwork(&app, ExploreItemKind::Playlist, format!("{index}"), false)
                .await
                .unwrap()
                .is_some()
        );
    }
    let warm = start.elapsed().as_secs_f64() * 1000.0;
    let fresh = serde_json::to_value(diagnostics::snapshot(&app).await.unwrap()).unwrap();
    assert_eq!(fresh["worker"]["completed"], 4);
    assert_eq!(fresh["worker"]["completed"], cold["worker"]["completed"]);
    assert_eq!(fresh["networkFetchMicros"], 0);
    let ipc_bytes = serde_json::to_vec(&descriptors).unwrap().len();
    tokio::time::timeout(Duration::from_secs(5), app.shutdown())
        .await
        .unwrap();
    json!({"coldFourRequestElapsedMs":elapsed,"warmFourRequestElapsedMs":warm,"descriptorIpcBytes":ipc_bytes,
        "inputEncodedBytes":bytes.len(),"cold":cold,"warm":fresh,
        "scope":"actual offlinelegacy request/migration/fullset queue+SQLite publication; warm requests noCPU/noNetwork; no browser paint measured"})
}
