use std::{io::Cursor, sync::Arc, time::Instant};

use image::{DynamicImage, ImageFormat, RgbImage};
use tauri::http::{Request, StatusCode};
use tokio_util::sync::CancellationToken;

use super::{Target, serving};
use crate::{
    app::App,
    explore::{
        ExploreCategory,
        artwork_store::{self, Publication},
    },
    media::explore_artwork::{Ladder, SourceClass, TransformWorker, VariantSet},
    qobuz::Credentials,
};

pub(super) fn set(color: u8) -> VariantSet {
    let image =
        DynamicImage::ImageRgb8(RgbImage::from_pixel(1000, 500, image::Rgb([color, 50, 90])));
    let mut encoded = Cursor::new(Vec::new());
    image.write_to(&mut encoded, ImageFormat::Png).unwrap();
    TransformWorker::default()
        .transform(
            encoded.get_ref(),
            SourceClass::Hires,
            Ladder::Playlist,
            &CancellationToken::new(),
        )
        .unwrap()
}

pub(super) fn app() -> (tempfile::TempDir, Arc<App>, String) {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_path_buf()).unwrap();
    let mut item = crate::explore::tests::sample_album("1", "Cover");
    item.kind = crate::qobuz::explore::ExploreItemKind::Playlist;
    let target = Target::new(item.artwork.as_deref().unwrap(), item.kind, false).unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.fingerprint = Some("account-a".into());
        state.explore.store_feed(
            ExploreCategory::Playlists,
            vec![],
            vec![item.clone()],
            Some(1),
            1,
            false,
            Instant::now(),
        );
    }
    app.storage
        .with_db(|db| {
            super::register_items(db, "account-a", &[item], Some("playlists"))
                .map_err(crate::error::AppError::database)
        })
        .unwrap();
    (directory, app, target.source.to_string())
}

pub(super) fn publish(
    app: &App,
    source: &str,
    set: &VariantSet,
    identity: i64,
    admitted: bool,
) -> bool {
    artwork_store::publish(
        &app.storage,
        Publication {
            account: "account-a",
            source,
            request_id: identity,
            set,
            legacy_hashes: &[],
            foreground: false,
        },
        || admitted,
    )
    .unwrap()
}

#[tokio::test]
async fn complete_sets_are_atomic_cancel_safe_revision_ordered_and_account_scoped() {
    let (_directory, app, source) = app();
    let original = set(20);
    let replacement = set(100);
    assert!(publish(&app, &source, &original, 10, true));
    assert!(!publish(&app, &source, &replacement, 11, false));
    assert_eq!(
        artwork_store::load(&app.storage, "account-a", &source)
            .unwrap()
            .revision,
        original.revision
    );
    assert!(publish(&app, &source, &replacement, 12, true));
    assert!(
        artwork_store::read_jpeg(&app.storage, "account-a", &source, &original.revision, 384)
            .is_some(),
        "previous descriptor stays usable during replacement"
    );
    assert!(!publish(&app, &source, &original, 11, true));
    let loaded = artwork_store::load(&app.storage, "account-a", &source).unwrap();
    assert_eq!(loaded.revision, replacement.revision);
    assert_eq!(loaded.variants.len(), 4);
    assert!(artwork_store::load(&app.storage, "account-b", &source).is_none());
    app.shutdown().await;
}

mod concurrency;
mod persistence;

#[tokio::test]
async fn serving_handler_returns_only_active_membership_bytes_and_invalidates_sessions() {
    let (_directory, app, source) = app();
    let generated = set(30);
    assert!(publish(&app, &source, &generated, 1, true));
    let session = app.state().explore.artwork_session();
    let descriptor = serving::descriptor(
        &session,
        0,
        &source,
        artwork_store::load(&app.storage, "account-a", &source).unwrap(),
    );
    let url = descriptor.variants[0].url.clone();
    #[cfg(windows)]
    assert!(url.starts_with("http://suonelo-artwork.localhost/"));
    #[cfg(not(windows))]
    assert!(url.starts_with("suonelo-artwork://localhost/"));
    let response = serving::respond(&app, Request::get(&url).body(vec![]).unwrap());
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["Content-Type"], "image/jpeg");
    assert_eq!(
        image::load_from_memory(response.body()).unwrap().width(),
        384
    );
    for bad in [
        format!("{url}?upstream=https://example.com"),
        url.replace(&source, &"0".repeat(64)),
        url.replace("/384", "/4096"),
        url.replace(&session, "../data"),
    ] {
        assert_eq!(
            serving::respond(&app, Request::get(bad).body(vec![]).unwrap()).status(),
            StatusCode::NOT_FOUND
        );
    }
    app.state().explore.clear();
    assert_eq!(
        serving::respond(&app, Request::get(&url).body(vec![]).unwrap()).status(),
        StatusCode::NOT_FOUND
    );
    app.shutdown().await;
}

#[test]
fn serving_protocol_dispatch_works_outside_tokio_runtime() {
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "regression test must run outside any Tokio runtime context"
    );
    let (_directory, app, source) = app();
    let generated = set(45);
    assert!(publish(&app, &source, &generated, 1, true));
    let session = app.state().explore.artwork_session();
    let descriptor = serving::descriptor(
        &session,
        0,
        &source,
        artwork_store::load(&app.storage, "account-a", &source).unwrap(),
    );
    let url = descriptor.variants[0].url.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    serving::dispatch(
        app.clone(),
        Request::get(&url).body(vec![]).unwrap(),
        move |response| {
            let _ = tx.send(response);
        },
    );
    let response = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("asynchronous protocol responder should receive response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["Content-Type"], "image/jpeg");
    assert_eq!(
        image::load_from_memory(response.body()).unwrap().width(),
        384
    );
    tauri::async_runtime::block_on(app.shutdown());
    assert_eq!(app.explore_artwork.serving.available_permits(), 8);
}

#[test]
fn serving_protocol_queues_burst_above_permit_limit_without_429() {
    let (_directory, app, source) = app();
    let generated = set(60);
    assert!(publish(&app, &source, &generated, 1, true));
    let session = app.state().explore.artwork_session();
    let descriptor = serving::descriptor(
        &session,
        0,
        &source,
        artwork_store::load(&app.storage, "account-a", &source).unwrap(),
    );
    let url = descriptor.variants[0].url.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    for _ in 0..16 {
        let tx = tx.clone();
        serving::dispatch(
            app.clone(),
            Request::get(&url).body(vec![]).unwrap(),
            move |response| {
                let _ = tx.send(response.status());
            },
        );
    }
    drop(tx);
    let statuses: Vec<_> = (0..16)
        .map(|_| {
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("burst artwork response")
        })
        .collect();
    assert!(
        statuses.iter().all(|&status| status == StatusCode::OK),
        "expected all 16 concurrent cover requests to succeed, got {statuses:?}"
    );
    tauri::async_runtime::block_on(app.shutdown());
    assert_eq!(app.explore_artwork.serving.available_permits(), 8);
}

#[tokio::test]
async fn publication_storage_failure_preserves_prior_set() {
    let (_directory, app, source) = app();
    let original = set(10);
    assert!(publish(&app, &source, &original, 1, true));
    app.storage.with_db(|db| { db.execute_batch("CREATE TEMP TRIGGER reject_artwork BEFORE INSERT ON explore_artwork_variants BEGIN SELECT RAISE(ABORT,'injected disk failure'); END;").map_err(crate::error::AppError::database) }).unwrap();
    let replacement = set(100);
    assert!(
        artwork_store::publish(
            &app.storage,
            Publication {
                account: "account-a",
                source: &source,
                request_id: 2,
                set: &replacement,
                legacy_hashes: &[],
                foreground: false,
            },
            || true
        )
        .is_err()
    );
    assert_eq!(
        artwork_store::load(&app.storage, "account-a", &source)
            .unwrap()
            .revision,
        original.revision
    );
    app.shutdown().await;
}
