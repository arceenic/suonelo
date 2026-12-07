use super::*;
use crate::explore::{cache::CachedFeedRecord, tests::sample_album};

#[tokio::test]
async fn legacy_disk_history_returns_offline_first_slice_then_tail_without_raw_cursor_guessing() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.fingerprint = Some("offline".into());
    }
    let record = CachedFeedRecord {
        category: crate::qobuz::explore::ExploreCategory::Awards,
        genres: vec![],
        items: (0..55)
            .map(|n| sample_album(&n.to_string(), "Offline"))
            .collect(),
        total: Some(200),
        next_offset: 144,
        has_more: true,
    };
    cache::save_feed(&app.storage, "offline", &record);
    let mut offset = 0;
    let mut ids = Vec::new();
    for sequence in 1..=3 {
        // Force disk reload between pages, as happens after native inactive-page trimming.
        app.state().explore.clear();
        let page = feed(
            &app,
            ExploreFeedRequest {
                sequence,
                category: record.category,
                genres: vec![],
                offset,
                refresh: false,
            },
        )
        .await
        .unwrap();
        assert!(page.cached);
        assert!(page.items.len() <= 24);
        ids.extend(page.items.into_iter().map(|item| item.id));
        offset = page.next_offset;
        assert!(page.has_more);
    }
    assert_eq!(ids, (0..55).map(|n| n.to_string()).collect::<Vec<_>>());
    assert_eq!(
        offset, 144,
        "only the final stored raw cursor is valid at the network boundary"
    );
    assert!(
        app.state()
            .explore
            .cached_page(record.category, &[], offset, Instant::now())
            .is_none()
    );
    app.shutdown().await;
}

#[test]
fn db_hydration_guard_rejects_account_epoch_fingerprint_or_shutdown_changes() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let mut state = app.state();
    state.fingerprint = Some("first".into());
    let epoch = state.account_epoch;
    assert!(super::super::check_account(&state, epoch, "first").is_ok());
    state.account_epoch += 1;
    assert!(super::super::check_account(&state, epoch, "first").is_err());
    state.account_epoch = epoch;
    state.fingerprint = Some("second".into());
    assert!(super::super::check_account(&state, epoch, "first").is_err());
    state.fingerprint = Some("first".into());
    state.closing = true;
    assert!(super::super::check_account(&state, epoch, "first").is_err());
}

#[tokio::test]
async fn root_pin_defaults_are_bounded_and_validated_geometry_replaces_one_category() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    app.state().fingerprint = Some("pins".into());
    for category in prefetch::ALL_CATEGORIES {
        let items: Vec<_> = (0..24)
            .map(|n| {
                let mut item = sample_album(&format!("{category:?}{n}"), "Pin");
                item.artwork = Some(format!("https://static.qobuz.com/{category:?}/{n}.jpg"));
                item
            })
            .collect();
        cache::save_feed(
            &app.storage,
            "pins",
            &CachedFeedRecord {
                category,
                genres: vec![],
                items: items.clone(),
                total: Some(24),
                next_offset: 24,
                has_more: false,
            },
        );
        app.state().explore.store_feed(
            category,
            vec![],
            items,
            Some(24),
            24,
            false,
            Instant::now(),
        );
    }
    let count = || {
        app.storage
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM explore_artwork_pins WHERE account_fp='pins'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(crate::error::AppError::database)
            })
            .unwrap()
    };
    assert_eq!(
        count(),
        54,
        "four 12-album viewports plus one six-playlist viewport"
    );
    let category = crate::qobuz::explore::ExploreCategory::NewReleases;
    let ids = (0..4).map(|n| format!("{category:?}{n}")).collect();
    crate::explore::artwork::pins::pin_viewport(
        &app,
        crate::explore::artwork::pins::ArtworkPinRequest { category, ids },
    )
    .await
    .unwrap();
    assert_eq!(count(), 46);
    let invalid = crate::explore::artwork::pins::ArtworkPinRequest {
        category,
        ids: vec!["foreign".into()],
    };
    assert!(
        crate::explore::artwork::pins::pin_viewport(&app, invalid)
            .await
            .is_err()
    );
    assert_eq!(count(), 46);
    app.shutdown().await;
}
