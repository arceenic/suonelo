use std::{io::Cursor, sync::mpsc, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat, RgbImage};
use tokio_util::sync::CancellationToken;

use super::{app, publish, set};
use crate::{
    explore::{
        artwork::{Target, artwork, ensure, plan_targets},
        artwork_store::{self, Publication},
        cache,
    },
    lifecycle::PowerEvent,
    media::explore_artwork::{Ladder, SourceClass},
    qobuz::explore::{ExploreCategory, ExploreItemKind},
};

#[tokio::test]
async fn same_source_unions_hires_roles_and_concurrent_requests_encode_only_once_offline() {
    let (_directory, app, _source) = app();
    let mut item = crate::explore::tests::sample_album("shared", "Shared");
    item.detail_artwork = item.artwork.clone();
    app.state().explore.store_feed(
        ExploreCategory::Awards,
        vec![],
        vec![item.clone()],
        Some(1),
        1,
        false,
        std::time::Instant::now(),
    );
    let raw = vec![
        Target::new(item.artwork.as_deref().unwrap(), item.kind, false).unwrap(),
        Target::new(item.artwork.as_deref().unwrap(), item.kind, true).unwrap(),
    ];
    let mut planned = plan_targets(raw);
    assert_eq!(planned.len(), 1);
    assert!(planned[0].hires);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::new(1201, 8))
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    cache::save_artwork(
        &app.storage,
        item.artwork.as_deref().unwrap(),
        true,
        &format!("data:image/png;base64,{}", STANDARD.encode(bytes.get_ref())),
    );
    let (card, detail, prefetched) = tokio::join!(
        artwork(&app, item.kind, item.id.clone(), false),
        artwork(&app, item.kind, item.id.clone(), true),
        ensure(&app, planned.remove(0), 0, false)
    );
    let card = card.unwrap().unwrap();
    let detail = detail.unwrap().unwrap();
    assert!(prefetched.unwrap().is_some());
    assert_eq!(card.revision, detail.revision);
    assert_eq!(card.variants.len(), 4);
    assert_eq!(app.explore_artwork.cpu.snapshot().completed, 1);
    assert!(cache::load_artwork(&app.storage, item.artwork.as_deref().unwrap(), true).is_none());
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_publication_cannot_block_sleep_or_admit_cancelled_replacement() {
    let (_directory, app, source) = app();
    let original = set(10);
    assert!(publish(&app, &source, &original, 1, true));
    let replacement = set(20);
    let storage = app.storage.clone();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let busy = tokio::task::spawn_blocking(move || {
        storage.with_db(|_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let storage = app.storage.clone();
    let next_source = source.clone();
    let cancel = CancellationToken::new();
    let guard = cancel.clone();
    let pending = tokio::task::spawn_blocking(move || {
        artwork_store::publish(
            &storage,
            Publication {
                account: "account-a",
                source: &next_source,
                request_id: 2,
                set: &replacement,
                legacy_hashes: &[],
                foreground: false,
            },
            || !guard.is_cancelled(),
        )
    });
    // Both operations complete while SQLite remains deliberately busy.
    app.state().account_epoch += 1;
    app.lifecycle.notify(PowerEvent::Suspend);
    cancel.cancel();
    assert_eq!(app.lifecycle.snapshot().cycle, 1);
    assert!(app.lifecycle.admission().is_none());
    release_tx.send(()).unwrap();
    busy.await.unwrap().unwrap();
    assert!(!pending.await.unwrap().unwrap());
    assert_eq!(
        artwork_store::load(&app.storage, "account-a", &source)
            .unwrap()
            .revision,
        original.revision
    );
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_db_completion_cannot_escape_hidden_or_changed_account_admission() {
    let (_directory, app, source) = app();
    assert!(publish(&app, &source, &set(10), 1, true));
    let storage = app.storage.clone();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let busy = tokio::task::spawn_blocking(move || {
        storage.with_db(|_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let request_app = app.clone();
    let request = tokio::spawn(async move {
        artwork(&request_app, ExploreItemKind::Playlist, "1".into(), false).await
    });
    tokio::task::yield_now().await;
    app.lifecycle.set_visible(false);
    app.state().clear_account();
    release_tx.send(()).unwrap();
    busy.await.unwrap().unwrap();
    assert!(request.await.unwrap().is_err());
    app.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_cpu_waiter_does_not_release_worker_or_escape_shutdown_join() {
    let (_directory, app, _) = app();
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::new(2048, 2048))
        .write_to(&mut bytes, ImageFormat::Png)
        .unwrap();
    let worker = app.explore_artwork.cpu.clone();
    let task_app = app.clone();
    let cancel = CancellationToken::new();
    let work_cancel = cancel.clone();
    let request = tokio::spawn(async move {
        worker
            .transform(
                &task_app,
                crate::explore::artwork_worker::TransformRequest {
                    bytes: bytes.into_inner(),
                    class: SourceClass::Hires,
                    ladder: Ladder::Album,
                    cancel: work_cancel,
                    cycle: 0,
                    identity: 1,
                    foreground: true,
                },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.explore_artwork.cpu.snapshot().running == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    request.abort();
    app.shutdown().await;
    let snapshot = app.explore_artwork.cpu.snapshot();
    assert_eq!(snapshot.running, 0);
    assert_eq!(snapshot.queued, 0);
    assert!(snapshot.cancelled >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_visibility_cycles_keep_retired_db_owners_physically_bounded() {
    let (_directory, app, _) = app();
    let storage = app.storage.clone();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let busy = tokio::task::spawn_blocking(move || {
        storage.with_db(|_| {
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        })
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut readers = Vec::new();
    for _ in 0..40 {
        let request_app = app.clone();
        let target = Target::new(
            "https://static.qobuz.com/cancelled.jpg",
            ExploreItemKind::Album,
            true,
        )
        .unwrap();
        readers.push(tokio::spawn(async move {
            ensure(&request_app, target, 0, true).await
        }));
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        app.lifecycle.set_visible(false);
        app.lifecycle.set_visible(true);
        assert!(app.explore_artwork.flights.lock().unwrap().len() <= 1);
        assert!(
            app.tasks.len() <= 20,
            "retired physical DB owners stay bounded across logical admission cycles"
        );
    }
    release_tx.send(()).unwrap();
    busy.await.unwrap().unwrap();
    app.lifecycle.set_visible(false);
    for reader in readers {
        let _ = reader.await.unwrap();
    }
    app.shutdown().await;
    assert_eq!(app.explore_artwork.owners.available_permits(), 16);
}
