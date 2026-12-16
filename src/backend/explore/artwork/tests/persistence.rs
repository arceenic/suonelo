use std::time::Instant;

use super::{app, publish, set};
use crate::{
    app::App,
    explore::{artwork_store, cache},
    qobuz::explore::{ExploreCategory, ExploreItemKind},
    storage::Storage,
};

#[tokio::test]
async fn durable_publication_tickets_survive_process_restart_independently_of_wall_clock() {
    let (directory, app, source) = app();
    let first = artwork_store::next_ticket(&app.storage).unwrap();
    assert!(publish(&app, &source, &set(10), first, true));
    app.shutdown().await;
    drop(app);
    let reopened = App::initialize_root(directory.path().to_path_buf()).unwrap();
    let second = artwork_store::next_ticket(&reopened.storage).unwrap();
    assert!(second > first);
    let replacement = set(30);
    assert!(publish(&reopened, &source, &replacement, second, true));
    assert_eq!(
        artwork_store::load(&reopened.storage, "account-a", &source)
            .unwrap()
            .revision,
        replacement.revision
    );
    reopened.shutdown().await;
}

#[test]
fn schema_seven_migrates_locally_without_deleting_legacy_offline_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE explore_artwork_cache (url_hash TEXT PRIMARY KEY,data_uri TEXT NOT NULL,byte_len INTEGER NOT NULL,fetched_at INTEGER NOT NULL);
        INSERT INTO explore_artwork_cache VALUES ('legacy','data:image/png;base64,legacy',28,1);
        PRAGMA user_version=7;").unwrap();
    drop(db);
    let (storage, _, _, _) = Storage::initialize(path).unwrap();
    storage
        .with_db(|db| {
            assert_eq!(
                db.pragma_query_value::<u32, _>(None, "user_version", |row| row.get(0))
                    .unwrap(),
                8
            );
            assert_eq!(
                db.query_row::<String, _, _>(
                    "SELECT data_uri FROM explore_artwork_cache",
                    [],
                    |row| row.get(0)
                )
                .unwrap(),
                "data:image/png;base64,legacy"
            );
            assert_eq!(
                db.query_row::<i64, _, _>(
                    "SELECT COUNT(*) FROM explore_artwork_variants",
                    [],
                    |row| row.get(0)
                )
                .unwrap(),
                0
            );
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn legacy_playlist_roles_survive_database_roundtrip_and_root_pin_validation() {
    let (_directory, app, _) = app();
    let mut item = crate::explore::tests::sample_album("compositions", "Different");
    item.kind = ExploreItemKind::Playlist;
    item.artwork = Some("https://static.qobuz.com/card.jpg".into());
    item.detail_artwork = Some("https://static.qobuz.com/detail.jpg".into());
    let record = cache::CachedFeedRecord {
        category: ExploreCategory::Playlists,
        genres: vec![],
        items: vec![item.clone()],
        total: Some(1),
        next_offset: 1,
        has_more: false,
    };
    cache::save_feed(&app.storage, "account-a", &record);
    let restored =
        cache::load_feed(&app.storage, "account-a", ExploreCategory::Playlists, &[]).unwrap();
    assert_eq!(restored.items[0].artwork, item.artwork);
    assert_eq!(restored.items[0].detail_artwork, item.detail_artwork);
    app.state().explore.store_feed(
        record.category,
        vec![],
        record.items,
        Some(1),
        1,
        false,
        Instant::now(),
    );
    assert!(
        app.state()
            .explore
            .root_artwork_targets(record.category, &["compositions".into()])
            .is_ok()
    );
    assert!(
        app.state()
            .explore
            .root_artwork_targets(record.category, &["unrelated".into()])
            .is_err()
    );
    app.shutdown().await;
}

#[tokio::test]
async fn legacy_low_res_cached_feeds_promote_to_detail_artwork_across_explore_tabs() {
    let (_directory, app, _) = app();
    let mut album = crate::explore::tests::sample_album("a-legacy", "Legacy Album");
    album.artwork = Some("https://static.qobuz.com/images/covers/qy/ts/cover_230.jpg".into());
    album.detail_artwork =
        Some("https://static.qobuz.com/images/covers/qy/ts/cover_600.jpg".into());
    for category in [
        ExploreCategory::NewReleases,
        ExploreCategory::Essentials,
        ExploreCategory::TopAlbums,
        ExploreCategory::Awards,
    ] {
        cache::save_feed(
            &app.storage,
            "account-a",
            &cache::CachedFeedRecord {
                category,
                genres: vec![],
                items: vec![album.clone()],
                total: Some(1),
                next_offset: 1,
                has_more: false,
            },
        );
        let restored = cache::load_feed(&app.storage, "account-a", category, &[]).unwrap();
        assert_eq!(
            restored.items[0].artwork.as_deref(),
            Some("https://static.qobuz.com/images/covers/qy/ts/cover_600.jpg")
        );
    }
    let mut playlist = crate::explore::tests::sample_album("p-legacy", "Legacy Playlist");
    playlist.kind = ExploreItemKind::Playlist;
    playlist.artwork =
        Some("https://static.qobuz.com/images/playlists/12345_abc_rectangle_mini.jpg".into());
    playlist.detail_artwork =
        Some("https://static.qobuz.com/images/playlists/12345_abc_rectangle.jpg".into());
    cache::save_feed(
        &app.storage,
        "account-a",
        &cache::CachedFeedRecord {
            category: ExploreCategory::Playlists,
            genres: vec![],
            items: vec![playlist],
            total: Some(1),
            next_offset: 1,
            has_more: false,
        },
    );
    let restored_pl =
        cache::load_feed(&app.storage, "account-a", ExploreCategory::Playlists, &[]).unwrap();
    assert_eq!(
        restored_pl.items[0].artwork.as_deref(),
        Some("https://static.qobuz.com/images/playlists/12345_abc_rectangle.jpg")
    );
    app.shutdown().await;
}

#[tokio::test]
async fn unpinned_sets_prune_to_byte_budget_while_protected_cost_is_reported() {
    let (_directory, app, source) = app();
    let original = set(10);
    assert!(publish(&app, &source, &original, 1, true));
    app.storage.with_db(|db| {
        for index in 0..7 {
            let key=format!("unpinned-{index}");
            db.execute("INSERT INTO explore_artwork_sets VALUES ('account-a',?1,'old',1,0,1,1,0,NULL,1,0)",[&key]).unwrap();
            db.execute("INSERT INTO explore_artwork_variants VALUES ('account-a',?1,'old',1,1,1,zeroblob(8388608),8388608,1)",[&key]).unwrap();
        }
        Ok(())
    }).unwrap();
    assert!(publish(&app, &source, &set(20), 2, true));
    let diagnostic = super::super::diagnostics::snapshot(&app).await.unwrap();
    let value = serde_json::to_value(diagnostic).unwrap();
    assert!(value["encodedBytes"].as_i64().unwrap() <= 48 * 1024 * 1024);
    assert!(value["pinnedEncodedBytes"].as_i64().unwrap() > 0);
    assert_eq!(value["protectedOverBudgetBytes"], 0);
    app.shutdown().await;
}

#[tokio::test]
async fn shared_legacy_source_migrates_once_then_reuses_encoded_set_only_with_receivers_membership()
{
    use crate::explore::artwork::{artwork, serving};
    use base64::Engine;
    let (_directory, app, source) = app();
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1000, 500)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    let uri = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(encoded.get_ref())
    );
    let url = "https://static.qobuz.com/images/cover.jpg";
    cache::save_artwork(&app.storage, url, false, &uri);
    cache::save_artwork(&app.storage, url, true, &uri);
    let first = artwork(&app, ExploreItemKind::Playlist, "1".into(), false)
        .await
        .unwrap()
        .unwrap();
    assert!(cache::load_artwork(&app.storage, url, false).is_none());
    assert!(cache::load_artwork(&app.storage, url, true).is_none());
    assert_eq!(app.explore_artwork.cpu.snapshot().completed, 1);
    let mut item = crate::explore::tests::sample_album("1", "Own catalog membership");
    item.kind = ExploreItemKind::Playlist;
    switch_to_receiving_account(&app, &item);
    assert!(artwork_store::reusable(&app.storage, "account-b", &source).is_none());
    let (session, epoch) = {
        let state = app.state();
        (state.explore.artwork_session(), state.account_epoch)
    };
    let unowned = serving::descriptor(
        &session,
        epoch,
        &source,
        artwork_store::load(&app.storage, "account-a", &source).unwrap(),
    );
    assert_eq!(
        serving::respond(
            &app,
            tauri::http::Request::get(&unowned.variants[0].url)
                .body(vec![])
                .unwrap()
        )
        .status(),
        404
    );
    app.state().explore.store_feed(
        ExploreCategory::Playlists,
        vec![],
        vec![item.clone()],
        Some(1),
        1,
        false,
        Instant::now(),
    );
    cache::save_feed(
        &app.storage,
        "account-b",
        &cache::CachedFeedRecord {
            category: ExploreCategory::Playlists,
            genres: vec![],
            items: vec![item],
            total: Some(1),
            next_offset: 1,
            has_more: false,
        },
    );
    let copied = artwork(&app, ExploreItemKind::Playlist, "1".into(), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copied.revision, first.revision);
    assert_eq!(app.explore_artwork.cpu.snapshot().completed, 1);
    assert!(artwork_store::load(&app.storage, "account-b", &source).is_some());
    assert_eq!(
        serving::respond(
            &app,
            tauri::http::Request::get(&copied.variants[0].url)
                .body(vec![])
                .unwrap()
        )
        .status(),
        200
    );
    app.shutdown().await;
}

#[tokio::test]
async fn protected_floor_cannot_self_evict_foreground_or_discard_unreplaced_legacy_bytes() {
    use crate::explore::artwork::{artwork, serving};
    use base64::Engine;
    let (_directory, app, _) = app();
    app.storage.with_db(|db| {
        for index in 0..7 {
            let source=format!("protected-{index}");
            db.execute("INSERT INTO explore_artwork_sets VALUES ('account-a',?1,'root',1,0,1,1,1,NULL,1,0)",[&source]).unwrap();
            db.execute("INSERT INTO explore_artwork_variants VALUES ('account-a',?1,'root',1,1,1,zeroblob(8388608),8388608,1)",[&source]).unwrap();
            db.execute("INSERT INTO explore_artwork_pins VALUES ('account-a','root',?1)",[&source]).unwrap();
        }
        Ok(())
    }).unwrap();
    let mut item = crate::explore::tests::sample_album("foreground", "Unpinned detail");
    item.kind = ExploreItemKind::Playlist;
    let url = "https://static.qobuz.com/new-foreground.png";
    item.artwork = Some(url.into());
    item.detail_artwork = item.artwork.clone();
    app.state().explore.store_detail(
        crate::explore::ExploreDetail {
            item,
            tracks: vec![],
            total: Some(0),
        },
        Instant::now(),
    );
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1000, 500)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let uri = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes.get_ref())
    );
    cache::save_artwork(&app.storage, url, true, &uri);
    let descriptor = artwork(&app, ExploreItemKind::Playlist, "foreground".into(), false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serving::respond(
            &app,
            tauri::http::Request::get(&descriptor.variants[0].url)
                .body(vec![])
                .unwrap()
        )
        .status(),
        200
    );
    assert!(cache::load_artwork(&app.storage, url, true).is_none());
    let metrics =
        serde_json::to_value(super::super::diagnostics::snapshot(&app).await.unwrap()).unwrap();
    assert!(metrics["leasedEncodedBytes"].as_i64().unwrap() > 0);
    assert!(metrics["protectedOverBudgetBytes"].as_i64().unwrap() > 0);
    let background = "https://static.qobuz.com/unprotected-background.png";
    cache::save_artwork(&app.storage, background, true, &uri);
    let source =
        artwork_store::source_hash(background, crate::media::explore_artwork::Ladder::Playlist);
    assert!(
        !artwork_store::publish(
            &app.storage,
            artwork_store::Publication {
                account: "account-a",
                source: &source,
                request_id: artwork_store::next_ticket(&app.storage).unwrap(),
                set: &set(70),
                legacy_hashes: &[cache::artwork_hash(background, true)],
                foreground: false
            },
            || true
        )
        .unwrap()
    );
    assert!(cache::load_artwork(&app.storage, background, true).is_some());
    app.shutdown().await;
}

fn switch_to_receiving_account(app: &App, item: &crate::qobuz::explore::ExploreItem) {
    {
        let mut state = app.state();
        state.clear_account();
        state.account = Some(crate::qobuz::Credentials::default());
        state.fingerprint = Some("account-b".into());
        let mut unrelated = item.clone();
        unrelated.id = "unrelated".into();
        unrelated.artwork = Some("https://static.qobuz.com/unrelated.jpg".into());
        state.explore.store_feed(
            ExploreCategory::Awards,
            vec![],
            vec![unrelated],
            Some(1),
            1,
            false,
            Instant::now(),
        );
    }
}
