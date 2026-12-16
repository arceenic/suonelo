use super::*;
use crate::{
    app::Destination,
    qobuz::{
        explore::ExploreItemKind,
        search::{Kind, row},
    },
};
use serde_json::json;
use std::time::Instant;

pub(super) fn sample_album(id: &str, title: &str) -> ExploreItem {
    ExploreItem {
        id: id.into(),
        kind: ExploreItemKind::Album,
        title: title.into(),
        byline: Some("Artist".into()),
        date: Some("2026-01-01".into()),
        edition: Some("(Deluxe)".into()),
        award: Some("Qobuzissime".into()),
        genre_id: Some(80),
        genre: Some("Jazz".into()),
        track_count: Some(10),
        duration: Some(2400),
        bit_depth: Some(24),
        sample_rate: Some(96.0),
        hires: Some(true),
        explicit: Some(false),
        streamable: Some(true),
        description: Some("Editorial pick".into()),
        artwork: Some("https://static.qobuz.com/images/cover.jpg".into()),
        detail_artwork: Some("https://static.qobuz.com/images/cover-hires.jpg".into()),
    }
}

#[test]
fn session_caches_within_ttl_expires_and_clears_on_account_switch() {
    let mut session = ExploreSession::default();
    let now = Instant::now();
    let stop = session.start(1).unwrap();
    assert!(!stop.is_cancelled());

    let genres = canonical_genres(vec![112, 80, 112]).unwrap();
    assert_eq!(genres, vec![80, 112]);

    session.store_feed(
        ExploreCategory::NewReleases,
        genres.clone(),
        vec![sample_album("001", "First Light")],
        Some(2),
        1,
        true,
        now,
    );
    let hit = session
        .cached_feed(
            ExploreCategory::NewReleases,
            &[80, 112],
            now + Duration::from_secs(599),
        )
        .unwrap();
    assert!(hit.cached);
    assert_eq!(hit.items.len(), 1);
    assert_eq!(hit.next_offset, 1);
    assert!(hit.has_more);
    assert_eq!(
        session
            .artwork_url(ExploreItemKind::Album, "001", false)
            .as_deref(),
        Some("https://static.qobuz.com/images/cover.jpg")
    );
    assert_eq!(
        session
            .artwork_url(ExploreItemKind::Album, "001", true)
            .as_deref(),
        Some("https://static.qobuz.com/images/cover-hires.jpg")
    );

    session.append_feed(
        ExploreCategory::NewReleases,
        genres.clone(),
        &[
            sample_album("001", "First Light"),
            sample_album("003", "Second Light"),
        ],
        Some(2),
        2,
        false,
        now,
    );
    let appended = session
        .cached_feed(
            ExploreCategory::NewReleases,
            &[80, 112],
            now + Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(appended.items.len(), 2);
    assert_eq!(appended.next_offset, 2);
    assert!(!appended.has_more);

    assert!(
        session
            .cached_feed(ExploreCategory::NewReleases, &[80, 112], now + FEED_TTL)
            .is_none()
    );

    session.store_feed(
        ExploreCategory::Awards,
        vec![],
        vec![sample_album("002", "Awarded")],
        Some(1),
        1,
        false,
        now,
    );
    session.clear();
    assert!(stop.is_cancelled());
    assert!(
        session
            .cached_feed(ExploreCategory::Awards, &[], now)
            .is_none()
    );
    assert!(
        session
            .artwork_url(ExploreItemKind::Album, "002", false)
            .is_none()
    );
}

#[tokio::test]
async fn submit_delegates_through_queue_enqueue_grouped_and_bookmarks() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let album_json = json!({
        "id": "alb1",
        "title": "Blue Note",
        "tracks_count": 8,
        "streamable": true,
        "artist": {"id": 42, "name": "Miles"}
    });
    let t1 = row(
        Kind::Track,
        &json!({"id": 101, "title": "One", "album": album_json}),
        None,
    )
    .unwrap();
    let t2 = row(
        Kind::Track,
        &json!({"id": 102, "title": "Two", "album": album_json}),
        None,
    )
    .unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.explore.store_detail(
            ExploreDetail {
                item: sample_album("alb1", "Blue Note"),
                tracks: vec![t1, t2],
                total: Some(8),
            },
            Instant::now(),
        );
    }

    // Two tracks from the same album group into one unified release row.
    let report = submit(
        &app,
        ExploreSubmissionRequest {
            kind: ExploreItemKind::Album,
            id: "alb1".into(),
            track_ids: vec!["101".into(), "102".into()],
            whole_item: false,
            destination: Destination::Downloads,
        },
    )
    .unwrap();
    assert_eq!(report.accepted, 2);
    assert_eq!(report.duplicates, 0);
    {
        let snap = app.state().queue.snapshot();
        assert_eq!(snap.jobs.len(), 1);
        assert_eq!(snap.jobs[0].title, "Blue Note");
        assert_eq!(snap.jobs[0].subtitle, "Miles · Album · 2 of 8 tracks");
    }

    // Playlist whole submission creates a playlist job; repeat is flagged as duplicate.
    let pl = submit(
        &app,
        ExploreSubmissionRequest {
            kind: ExploreItemKind::Playlist,
            id: "555".into(),
            track_ids: vec![],
            whole_item: true,
            destination: Destination::Downloads,
        },
    )
    .unwrap();
    assert_eq!(pl.accepted, 1);
    let pl_dup = submit(
        &app,
        ExploreSubmissionRequest {
            kind: ExploreItemKind::Playlist,
            id: "555".into(),
            track_ids: vec![],
            whole_item: true,
            destination: Destination::Downloads,
        },
    )
    .unwrap();
    assert_eq!(pl_dup.accepted, 0);
    assert_eq!(pl_dup.duplicates, 1);

    // Bookmark whole album.
    let bm = submit(
        &app,
        ExploreSubmissionRequest {
            kind: ExploreItemKind::Album,
            id: "alb1".into(),
            track_ids: vec![],
            whole_item: true,
            destination: Destination::Bookmarks,
        },
    )
    .unwrap();
    assert_eq!(bm.accepted, 1);
    assert_eq!(app.state().bookmarks.len(), 1);

    app.state().queue.clear_downloads();
    app.shutdown().await;
}

#[tokio::test]
async fn sqlite_explore_cache_persists_feeds_artwork_and_reports_empty_categories() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.fingerprint = Some("acct-fp-1".into());
    }

    let populated = cache::CachedFeedRecord {
        category: ExploreCategory::Playlists,
        genres: vec![],
        items: vec![sample_album("pl1", "Warm Tape")],
        total: Some(1),
        next_offset: 1,
        has_more: false,
    };
    let empty_awards = cache::CachedFeedRecord {
        category: ExploreCategory::Awards,
        genres: vec![],
        items: vec![],
        total: Some(0),
        next_offset: 0,
        has_more: false,
    };
    cache::save_feed(&app.storage, "acct-fp-1", &populated);
    cache::save_feed(&app.storage, "acct-fp-1", &empty_awards);
    let mut legacy_png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut legacy_png, image::ImageFormat::Png)
        .unwrap();
    let legacy_uri = format!(
        "data:image/png;base64,{}",
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            legacy_png.get_ref()
        )
    );
    cache::save_artwork(
        &app.storage,
        "https://static.qobuz.com/images/cover.jpg",
        false,
        &legacy_uri,
    );

    // Account isolation: another fingerprint must not see acct-fp-1 feeds.
    assert!(cache::load_feed(&app.storage, "acct-fp-2", ExploreCategory::Playlists, &[]).is_none());

    // empty_categories hydrates from SQLite and reports Awards as empty while Playlists is populated.
    let empty = empty_categories(&app, vec![]).await.unwrap();
    assert_eq!(empty, vec![ExploreCategory::Awards]);

    // explore::feed serves directly from SQLite/memory cache without hitting Qobuz.
    let loaded = feed(
        &app,
        ExploreFeedRequest {
            sequence: 10,
            category: ExploreCategory::Playlists,
            genres: vec![],
            offset: 0,
            refresh: false,
        },
    )
    .await
    .unwrap();
    assert!(loaded.cached);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].id, "pl1");

    // The formerly truncated PNG fixture is now decodable so legacy offline migration exercises codecs.
    let art = artwork(&app, ExploreItemKind::Album, "pl1".into(), false)
        .await
        .unwrap();
    let art = art.unwrap();
    assert_eq!(art.variants.len(), 1);
    assert_eq!((art.variants[0].width, art.variants[0].height), (1, 1));
    assert!(art.variants[0].encoded_bytes > 0);
    assert!(
        cache::load_artwork(
            &app.storage,
            "https://static.qobuz.com/images/cover.jpg",
            false
        )
        .is_none()
    );

    cache::clear_feeds(&app.storage);
    assert!(cache::load_feed(&app.storage, "acct-fp-1", ExploreCategory::Playlists, &[]).is_none());

    app.shutdown().await;
}

#[test]
fn tracked_async_task_spawn_works_outside_tokio_runtime() {
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "regression test must run outside any Tokio runtime context"
    );
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    app.spawn_task(async move {
        let _ = tx.send(true);
    });
    assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap());
    tauri::async_runtime::block_on(app.shutdown());
}

#[test]
fn explore_prefetch_session_deduplicates_within_ttl_and_cancels_when_disabled() {
    let mut session = ExploreSession::default();
    let now = Instant::now();
    let first = session
        .begin_prefetch(1, now)
        .expect("first prefetch admitted");
    assert!(!first.is_cancelled());
    assert!(
        session
            .begin_prefetch(1, now + std::time::Duration::from_secs(30))
            .is_none(),
        "repeated focus within TTL should not restart background prefetch"
    );
    session.cancel_prefetch();
    assert!(
        first.is_cancelled(),
        "disabling Pre-fetch Explore cancels active prefetch"
    );
    let restarted = session
        .begin_prefetch(1, now + std::time::Duration::from_secs(31))
        .expect("re-enabling Pre-fetch Explore admits prefetch immediately");
    assert!(!restarted.is_cancelled());
}
