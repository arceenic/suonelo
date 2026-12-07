use super::*;
use crate::explore::tests::sample_album;
use crate::qobuz::explore::EXPLORE_PAGE_SIZE;
use std::time::Duration;

#[test]
fn inactive_roots_filters_and_artwork_urls_are_bounded_together() {
    let mut session = ExploreSession::default();
    let now = Instant::now();
    for cat in prefetch::ALL_CATEGORIES {
        session.store_feed(
            cat,
            vec![],
            (0..80)
                .map(|n| sample_album(&format!("root{cat:?}{n}"), "Root"))
                .collect(),
            None,
            180,
            true,
            now,
        );
    }
    for genre in 1..30 {
        session.select_feed(ExploreCategory::NewReleases, &[genre]);
        session.store_feed(
            ExploreCategory::NewReleases,
            vec![genre],
            (0..90)
                .map(|n| sample_album(&format!("g{genre}-{n}"), "Filter"))
                .collect(),
            None,
            190,
            true,
            now + Duration::from_secs(genre.into()),
        );
    }
    assert_eq!(session.feeds.len(), 10);
    assert_eq!(session.fresh_feed_count(&[], now), 5);
    assert_eq!(
        session
            .feeds
            .values()
            .filter(|entry| entry.value.items.len() > EXPLORE_PAGE_SIZE)
            .count(),
        1
    );
    assert!(
        session
            .artwork_url(ExploreItemKind::Album, "g1-0", false)
            .is_none()
    );
    assert!(
        session
            .artwork_url(ExploreItemKind::Album, "g29-89", false)
            .is_some()
    );
    assert!(
        session
            .feeds
            .iter()
            .filter(|(key, _)| Some(*key) != session.active_feed.as_ref())
            .all(|(_, entry)| entry.value.items.len() <= EXPLORE_PAGE_SIZE)
    );
}

#[test]
fn legacy_unique_items_preserve_raw_cursor_across_cache_slices_and_append() {
    let mut session = ExploreSession::default();
    let cat = ExploreCategory::Awards;
    let now = Instant::now();
    session.select_feed(cat, &[]);
    session.store_feed(
        cat,
        vec![],
        (0..55)
            .map(|n| sample_album(&n.to_string(), "Cached"))
            .collect(),
        Some(250),
        168,
        true,
        now,
    );
    let first = session.cached_page(cat, &[], 0, now).unwrap();
    assert_eq!(first.items.len(), 24);
    assert_eq!(first.next_offset, CACHED_OFFSET + 24);
    let second = session
        .cached_page(cat, &[], first.next_offset, now)
        .unwrap();
    assert_eq!(second.items[0].id, "24");
    let tail = session
        .cached_page(cat, &[], second.next_offset, now)
        .unwrap();
    assert_eq!(tail.items.len(), 7);
    assert_eq!(
        tail.next_offset, 168,
        "final upstream raw cursor includes duplicates/filtered/empty raw pages"
    );
    assert!(tail.has_more);
    assert!(
        session
            .cached_page(cat, &[], tail.next_offset, now)
            .is_none(),
        "the raw boundary must fetch upstream"
    );
    session.append_feed(
        cat,
        vec![],
        &[sample_album("54", "Duplicate"), sample_album("new", "New")],
        Some(250),
        192,
        false,
        now,
    );
    let record = session.feed_record(cat, &[]).unwrap();
    assert_eq!(record.items.len(), 56);
    assert_eq!(record.next_offset, 192);
    assert!(!record.has_more);
    session.select_feed(ExploreCategory::Playlists, &[]);
    assert_eq!(session.feeds[&(cat, vec![])].value.items.len(), 24);
    let warm = session.cached_page(cat, &[], 0, now).unwrap();
    assert_eq!(warm.next_offset, CACHED_OFFSET + 24);
    assert!(
        session
            .cached_page(cat, &[], warm.next_offset, now)
            .is_none(),
        "trimmed tails are disk-owned"
    );
}

#[test]
fn detail_pin_survives_feed_pressure_and_ttl_until_leaving_detail() {
    let mut session = ExploreSession::default();
    let now = Instant::now();
    session.store_detail(
        ExploreDetail {
            item: sample_album("open", "Pinned"),
            tracks: vec![],
            total: None,
        },
        now,
    );
    for genre in 1..25 {
        session.hydrate_feed(
            ExploreCategory::Awards,
            vec![genre],
            vec![sample_album(&genre.to_string(), "Other")],
            None,
            1,
            false,
            now,
        );
    }
    assert!(
        session
            .cached_detail(ExploreItemKind::Album, "open", now + FEED_TTL)
            .is_some()
    );
    session.close_detail();
    assert!(
        session
            .cached_detail(ExploreItemKind::Album, "open", now + FEED_TTL)
            .is_none()
    );
    for n in 0..12 {
        session.store_detail(
            ExploreDetail {
                item: sample_album(&format!("detail{n}"), "Recent"),
                tracks: vec![],
                total: None,
            },
            now + Duration::from_secs(n),
        );
    }
    assert_eq!(session.details.len(), 4);
    assert!(
        session
            .find_item(ExploreItemKind::Album, "detail0")
            .is_none()
    );
    assert!(
        session
            .find_item(ExploreItemKind::Album, "detail11")
            .is_some()
    );
}

#[tokio::test]
async fn open_playlist_submission_keeps_track_parent_metadata_after_inactive_cache_pressure() {
    use crate::{
        app::{App, Destination},
        explore::{ExploreSubmissionRequest, submit},
        qobuz::{
            Credentials,
            search::{Kind, row},
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let track = row(
        Kind::Track,
        &serde_json::json!({ "id": 101, "title": "One", "album": {
            "id": "release1", "title": "Pinned parent", "tracks_count": 8, "streamable": true,
            "artist": {"id": 42, "name": "Artist"}
        }}),
        None,
    )
    .unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        let mut item = sample_album("playlist1", "Open playlist");
        item.kind = ExploreItemKind::Playlist;
        state.explore.store_detail(
            ExploreDetail {
                item,
                tracks: vec![track],
                total: Some(1),
            },
            Instant::now(),
        );
        for genre in 1..30 {
            state.explore.hydrate_feed(
                ExploreCategory::Awards,
                vec![genre],
                vec![sample_album(&genre.to_string(), "Inactive")],
                None,
                1,
                false,
                Instant::now(),
            );
        }
    }
    let report = submit(
        &app,
        ExploreSubmissionRequest {
            kind: ExploreItemKind::Playlist,
            id: "playlist1".into(),
            track_ids: vec!["101".into()],
            whole_item: false,
            destination: Destination::Downloads,
        },
    )
    .unwrap();
    assert_eq!(report.accepted, 1);
    let queue = app.state().queue.snapshot();
    assert_eq!(queue.jobs[0].title, "Pinned parent");
    assert_eq!(queue.jobs[0].subtitle, "Artist · Album · 1 of 8 tracks");
    app.state().queue.clear_downloads();
    app.shutdown().await;
}

#[test]
fn late_longer_cache_hydration_cannot_replace_a_fresh_network_first_page() {
    let mut session = ExploreSession::default();
    let cat = ExploreCategory::NewReleases;
    let now = Instant::now();
    session.select_feed(cat, &[]);
    session.store_feed(
        cat,
        vec![],
        (0..24)
            .map(|n| sample_album(&format!("new{n}"), "Fresh"))
            .collect(),
        Some(60),
        42,
        true,
        now,
    );
    session.hydrate_feed(
        cat,
        vec![],
        (0..48)
            .map(|n| sample_album(&format!("old{n}"), "Old disk history"))
            .collect(),
        Some(200),
        144,
        false,
        now + Duration::from_secs(1),
    );
    let page = session
        .cached_feed(cat, &[], now + Duration::from_secs(1))
        .unwrap();
    assert_eq!(page.items.len(), 24);
    assert!(page.items.iter().all(|item| item.id.starts_with("new")));
    assert_eq!(page.total, Some(60));
    assert_eq!(page.next_offset, 42);
    assert!(page.has_more);
}
