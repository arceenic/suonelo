use super::{
    candidates::{Candidates, Detail},
    catalog::Catalog,
    genres::genre_matches,
    rank::{self, Scores, Sort},
    session::Budget,
    *,
};
use crate::{
    app::App,
    error::AppError,
    qobuz::{
        Credentials, QobuzError,
        search::{Id, Kind, Page, row},
    },
    vault::Vault,
};
use serde_json::json;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

fn settings(query: &str, sequence: u64, kind: Kind) -> Query {
    Query {
        sequence,
        generation: sequence,
        query: query.into(),
        genres: Vec::new(),
        sort: Sort::Relevance,
        kind,
        action: Action::Start,
        cursor: None,
    }
}

#[test]
fn filtered_pages_advance_by_provider_length_and_stop_on_replay() {
    let mut candidates = Candidates::default();
    let page = |offset| Page {
        offset,
        length: 20,
        rows: Vec::new(),
        total: Some(100),
        ids: (0..20).map(|id| Some(id.to_string())).collect(),
    };
    candidates.push(page(0));
    assert_eq!(candidates.offset, 20);
    assert!(candidates.cursor.is_some());
    candidates.push(page(20));
    assert!(candidates.cursor.is_none());
}

#[test]
fn bundle_paths_reference_known_distinct_genres() {
    let ids = genres()
        .iter()
        .map(|genre| genre.id)
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), genres().len());
    assert_eq!(ids.len(), 183);
    for genre in genres() {
        assert_eq!(genre.path.first().copied(), Some(genre.id));
        assert_eq!(genre.path.get(1).copied(), genre.parent);
        assert_eq!(
            genre.path.len(),
            genre.path.iter().copied().collect::<HashSet<_>>().len()
        );
        assert!(genre.path.iter().all(|id| ids.contains(id)));
        assert!(genre.storefront_path.iter().all(|id| ids.contains(id)));
        assert!(!genre.label.trim().is_empty());
    }
    let child = genres()
        .iter()
        .find(|genre| genre.parent.is_some())
        .unwrap();
    assert!(genre_matches(
        &HashSet::from([child.parent.unwrap()]),
        Some(child.id)
    ));
    assert!(!genre_matches(
        &HashSet::from([child.parent.unwrap()]),
        None
    ));
    assert!(genre_matches(&ids, None));
    assert!(genre_matches(&HashSet::from([91]), Some(197)));
    assert!(genre_matches(&HashSet::from([112]), Some(119)));
}

#[test]
fn derivation_and_track_context_keep_their_scopes() {
    let mut catalog = Catalog::new(
        1,
        "petal ari".into(),
        rank::words("petal ari"),
        HashSet::new(),
        Sort::Relevance,
    );
    let album = json!({"id":"001","title":"Petal","streamable":true,"artist":{"id":10,"name":"Ariana Grande"}});
    let context = row(Kind::Track, &json!({"id":1,"title":"Window Light","album":album,"performer":{"id":10,"name":"Ariana Grande"}}), None).unwrap();
    let direct = row(
        Kind::Track,
        &json!({"id":2,"title":"Petal","album":album,"performer":{"id":10,"name":"Ariana Grande"}}),
        None,
    )
    .unwrap();
    let unrelated = row(Kind::Track, &json!({"id":3,"title":"Petal Ari","album":{"id":"other","title":"Another Album","artist":{"id":50,"name":"Other"}}}), None).unwrap();
    for item in [context, direct, unrelated] {
        catalog
            .groups
            .get_mut(&Kind::Track)
            .unwrap()
            .insert_row(item);
    }
    assert_eq!(
        catalog
            .rows(Kind::Track, &Scores::new())
            .iter()
            .map(|row| row.key.id.as_str())
            .collect::<Vec<_>>(),
        ["3", "2", "1"]
    );
    assert_eq!(
        catalog
            .rows(Kind::Artist, &Scores::new())
            .iter()
            .map(|row| row.key.id.as_str())
            .collect::<Vec<_>>(),
        ["10"]
    );
}

#[tokio::test]
async fn cancellation_drops_the_active_future_and_rejects_a_late_generation() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let (sent, received) = tokio::sync::oneshot::channel::<()>();
    let stop = app.state().search.start(1).unwrap();
    let budget = Budget::new(stop);
    let task = async {
        let _drop_signal = sent;
        std::future::pending::<std::result::Result<(), QobuzError>>().await
    };
    let account = Credentials::default();
    let result = tokio::join!(budget.request(&app, &account, task), async {
        tokio::task::yield_now().await;
        app.state().search.start(2).unwrap();
    });
    assert_eq!(result.0.unwrap_err().code, "search_cancelled");
    assert!(received.await.is_err());
    assert!(app.state().search.check(1).is_err());
    assert!(app.state().search.check(2).is_ok());
}

#[tokio::test]
async fn an_expired_search_budget_drops_an_unfinished_operation() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let budget = Budget {
        stop: CancellationToken::new(),
        deadline: Instant::now(),
    };
    let work = std::future::pending::<std::result::Result<(), QobuzError>>();
    let result = budget.request(&app, &Credentials::default(), work).await;
    assert_eq!(result.unwrap_err().code, "search_timeout");
}

#[tokio::test]
async fn failed_bookmark_parent_insertion_leaves_the_child_and_ledger_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let mut catalog = Catalog::new(
        1,
        "petal".into(),
        rank::words("petal"),
        HashSet::new(),
        Sort::Relevance,
    );
    let album = row(
        Kind::Album,
        &json!({
            "id":"001","title":"Petal","streamable":true,"artist":{"id":10,"name":"Ariana Grande"}
        }),
        None,
    )
    .unwrap();
    catalog
        .groups
        .get_mut(&Kind::Album)
        .unwrap()
        .insert_row(album);
    let mut child = crate::storage::Bookmark::new(
        1,
        crate::qobuz::normalize_link("https://play.qobuz.com/track/123").unwrap(),
        "Pending".into(),
    );
    child.release_id = Some("001".into());
    app.storage.save_bookmarks([&child]).unwrap();
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.search.catalog = Some(catalog);
        state.next_bookmark = 2;
        state.bookmarks.insert(1, child);
    }
    app.storage
        .open()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER stop_parent BEFORE INSERT ON bookmarks
         BEGIN SELECT raise(ABORT, 'test insertion failure'); END;",
        )
        .unwrap();
    let selection = || {
        serde_json::from_value(json!({
            "generation":1,"category":"album","wholeRelease":false,
            "selected":[{"kind":"album","id":"001"}],"destination":"bookmarks"
        }))
        .unwrap()
    };
    let review = prepare(&app, selection()).unwrap();
    assert!(commit(&app, review.token.unwrap()).is_err());
    assert!(app.state().bookmarks.contains_key(&1));
    assert_eq!(app.storage.search_scores().unwrap().1, 0);
    app.storage
        .open()
        .unwrap()
        .execute_batch("DROP TRIGGER stop_parent;")
        .unwrap();
    let review = prepare(&app, selection()).unwrap();
    let report = commit(&app, review.token.unwrap()).unwrap();
    assert_eq!(report.accepted.len(), 1);
    assert!(!app.state().bookmarks.contains_key(&1));
    app.state().queue.clear_downloads();
    assert_eq!(app.storage.search_scores().unwrap().1, 1);
    app.shutdown().await;
}

#[tokio::test]
async fn search_commit_groups_same_release_tracks_and_upgrades_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let mut catalog = Catalog::new(
        1,
        "petal".into(),
        rank::words("petal"),
        HashSet::new(),
        Sort::Relevance,
    );
    let album_json = json!({
        "id": "001",
        "title": "Petal",
        "tracks_count": 12,
        "streamable": true,
        "artist": {"id": 10, "name": "Ariana Grande"}
    });
    let album = Arc::new(row(Kind::Album, &album_json, None).unwrap());
    let t1 = row(
        Kind::Track,
        &json!({"id": 101, "title": "Intro", "media_number": 1, "track_number": 1, "streamable": true, "album": album_json}),
        Some(album.clone()),
    )
    .unwrap();
    let t2 = row(
        Kind::Track,
        &json!({"id": 102, "title": "Bloom", "media_number": 1, "track_number": 2, "streamable": true, "album": album_json}),
        Some(album.clone()),
    )
    .unwrap();
    let t3 = row(
        Kind::Track,
        &json!({"id": 103, "title": "Close", "media_number": 1, "track_number": 3, "streamable": true, "album": album_json}),
        Some(album.clone()),
    )
    .unwrap();
    let mut pages = Candidates::default();
    for track in [t1, t2, t3] {
        pages.insert_row(track);
    }
    catalog.details.insert(
        Id {
            kind: Kind::Album,
            id: "001".into(),
        },
        Detail::new((*album).clone(), pages),
    );
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.search.catalog = Some(catalog);
    }

    // Select 2 tracks from the same release -> 1 release row with 2 of 12 subtitle.
    let req1 = serde_json::from_value(json!({
        "generation": 1,
        "category": "album",
        "detail": {"kind": "album", "id": "001"},
        "wholeRelease": false,
        "selected": [{"kind": "track", "id": "102"}, {"kind": "track", "id": "101"}],
        "destination": "downloads"
    }))
    .unwrap();
    let review1 = prepare(&app, req1).unwrap();
    let report1 = commit(&app, review1.token.unwrap()).unwrap();
    assert_eq!(report1.accepted.len(), 2);
    assert!(report1.skipped.is_empty());
    {
        let snap = app.state().queue.snapshot();
        assert_eq!(snap.jobs.len(), 1);
        assert_eq!(snap.jobs[0].title, "Petal");
        assert_eq!(
            snap.jobs[0].subtitle,
            "Ariana Grande · Album · 2 of 12 tracks"
        );
    }

    // Re-selecting track 101 + new track 103 skips 101 and merges 103 into the same row.
    let req2 = serde_json::from_value(json!({
        "generation": 1,
        "category": "album",
        "detail": {"kind": "album", "id": "001"},
        "wholeRelease": false,
        "selected": [{"kind": "track", "id": "101"}, {"kind": "track", "id": "103"}],
        "destination": "downloads"
    }))
    .unwrap();
    let review2 = prepare(&app, req2).unwrap();
    let report2 = commit(&app, review2.token.unwrap()).unwrap();
    assert_eq!(report2.accepted.len(), 1);
    assert_eq!(report2.accepted[0].id, "103");
    assert_eq!(report2.skipped.len(), 1);
    assert_eq!(report2.skipped[0].id, "101");
    {
        let snap = app.state().queue.snapshot();
        assert_eq!(snap.jobs.len(), 1);
        assert_eq!(
            snap.jobs[0].subtitle,
            "Ariana Grande · Album · 3 of 12 tracks"
        );
    }

    // Selecting whole release upgrades the partial row in place; repeating it skips as duplicate.
    let req3 = || {
        serde_json::from_value(json!({
            "generation": 1,
            "category": "album",
            "detail": {"kind": "album", "id": "001"},
            "wholeRelease": true,
            "selected": [{"kind": "album", "id": "001"}],
            "destination": "downloads"
        }))
        .unwrap()
    };
    let review3 = prepare(&app, req3()).unwrap();
    let report3 = commit(&app, review3.token.unwrap()).unwrap();
    assert_eq!(report3.accepted.len(), 1);
    assert!(report3.skipped.is_empty());
    assert_eq!(app.state().queue.snapshot().jobs.len(), 1);
    assert_eq!(
        app.state().queue.snapshot().jobs[0].subtitle,
        "Ariana Grande · Album · 12 tracks"
    );

    let review4 = prepare(&app, req3()).unwrap();
    let report4 = commit(&app, review4.token.unwrap()).unwrap();
    assert!(report4.accepted.is_empty());
    assert_eq!(report4.skipped.len(), 1);
    app.shutdown().await;
}

#[tokio::test]
async fn typing_search_does_not_record_recent_whereas_commit_detail_and_record_do() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    app.storage
        .with_db(|db| recent::migrate(db).map_err(AppError::database))
        .unwrap();

    let album_json = json!({
        "id": "001", "title": "Petal", "tracks_count": 1, "streamable": true,
        "artist": {"id": 10, "name": "Ariana Grande"}
    });
    let album = row(Kind::Album, &album_json, None).unwrap();
    let mut catalog = Catalog::new(
        1,
        "typing only".into(),
        rank::words("typing only"),
        HashSet::new(),
        Sort::Relevance,
    );
    catalog
        .groups
        .get_mut(&Kind::Album)
        .unwrap()
        .insert_row(album.clone());
    {
        let mut state = app.state();
        state.account = Some(Credentials::default());
        state.search.catalog = Some(catalog);
    }

    // Debounced typing / filter / sort query calls never insert into profile_recent_searches.
    let mut filter_req = settings("typing only", 1, Kind::Album);
    filter_req.action = Action::Sort;
    filter_req.sort = Sort::NameAsc;
    let _ = query(&app, filter_req).await.unwrap();
    let _ = query(&app, settings("", 2, Kind::Album)).await.unwrap();
    assert!(app.storage.list_recent_searches().unwrap().is_empty());

    // Explicit record_recent_search records.
    app.storage.record_recent_search("Manual Enter").unwrap();
    assert_eq!(
        app.storage
            .list_recent_searches()
            .unwrap()
            .iter()
            .map(|r| r.query.as_str())
            .collect::<Vec<_>>(),
        ["Manual Enter"]
    );

    // detail() records catalog.query.
    let detail_pages = Candidates {
        total: Some(0),
        ..Default::default()
    };
    let mut detail_cat = Catalog::new(
        3,
        "Detail Drilldown".into(),
        rank::words("Detail Drilldown"),
        HashSet::new(),
        Sort::Relevance,
    );
    detail_cat.details.insert(
        Id {
            kind: Kind::Album,
            id: "001".into(),
        },
        Detail::new(album.clone(), detail_pages),
    );
    app.state().search.catalog = Some(detail_cat);
    let _ = detail(
        &app,
        DetailRequest {
            sequence: 3,
            generation: 3,
            key: Id {
                kind: Kind::Album,
                id: "001".into(),
            },
            cursor: None,
            retry: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        app.storage.list_recent_searches().unwrap()[0].query,
        "Detail Drilldown"
    );

    // submit::commit() records catalog.query.
    let mut commit_cat = Catalog::new(
        4,
        "Petal".into(),
        rank::words("Petal"),
        HashSet::new(),
        Sort::Relevance,
    );
    commit_cat
        .groups
        .get_mut(&Kind::Album)
        .unwrap()
        .insert_row(album);
    app.state().search.catalog = Some(commit_cat);
    let review = prepare(
        &app,
        serde_json::from_value(json!({
            "generation": 4, "category": "album", "wholeRelease": false,
            "selected": [{"kind": "album", "id": "001"}], "destination": "downloads"
        }))
        .unwrap(),
    )
    .unwrap();
    let _ = commit(&app, review.token.unwrap()).unwrap();
    assert_eq!(
        app.storage.list_recent_searches().unwrap()[0].query,
        "Petal"
    );

    app.state().queue.clear_downloads();
    app.shutdown().await;
}

#[tokio::test]
#[ignore = "Requires live Qobuz access and explicitly selected protected credentials"]
async fn live_search_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_path_buf()).unwrap();
    let vault = Vault::new(std::env::var_os("SUONELO_SEARCH_VAULT").unwrap().into());
    let account = vault
        .credentials()
        .expect("Could not open the selected vault");
    #[cfg(not(target_os = "macos"))]
    let validation = app.qobuz.validate_account(account);
    #[cfg(target_os = "macos")]
    let validation = app.qobuz.validate_account(account, false, None);
    let (account, _) = tokio::time::timeout(Duration::from_secs(12), validation)
        .await
        .expect("Account validation timed out")
        .unwrap_or_else(|error| panic!("Account validation: {}", error.code));
    {
        let mut state = app.state();
        state.account = Some(account);
    }
    for (sequence, text) in [(1, "petal ariana"), (2, "petal ari")] {
        let start = Instant::now();
        let result = query(&app, settings(text, sequence, Kind::Album))
            .await
            .unwrap();
        let releases = &result.groups[&Kind::Album];
        let tracks = &result.groups[&Kind::Track];
        let artists = &result.groups[&Kind::Artist];
        let first_release = &releases.rows[0];
        assert!(
            first_release.title.eq_ignore_ascii_case("petal")
                && first_release
                    .credits
                    .iter()
                    .any(|credit| credit.id == "713899"),
            "{text} led with {:?}",
            first_release
        );
        let first_track = &tracks.rows[0];
        assert!(
            first_track.title.eq_ignore_ascii_case("petal")
                && first_track
                    .credits
                    .iter()
                    .any(|credit| credit.id == "713899"),
            "{text} led with {:?}",
            first_track
        );
        assert!(artists.rows.iter().any(|row| row.key.id == "713899"));
        assert!(
            releases
                .rows
                .iter()
                .any(|row| row.explicit == Some(true) && row.title.eq_ignore_ascii_case("petal"))
        );
        assert!(
            releases
                .rows
                .iter()
                .any(|row| row.explicit == Some(false) && row.title.eq_ignore_ascii_case("petal"))
        );
        println!(
            "{text}: {} releases, {} tracks, {} artists in {} ms",
            releases.count,
            tracks.count,
            artists.count,
            start.elapsed().as_millis()
        );
    }
    let mut next = settings("petal ari", 3, Kind::Track);
    next.generation = 2;
    next.action = Action::More;
    next.cursor = app.state().search.catalog(2).unwrap().groups[&Kind::Track]
        .cursor
        .clone();
    let next = query(&app, next).await.unwrap();
    assert!(next.groups[&Kind::Track].error.is_none());
    let artist = detail(
        &app,
        DetailRequest {
            sequence: 4,
            generation: 2,
            key: Id {
                kind: Kind::Artist,
                id: "713899".into(),
            },
            cursor: None,
            retry: false,
        },
    )
    .await
    .unwrap();
    assert!(artist.group.error.is_none());
    assert!(
        artist
            .group
            .rows
            .iter()
            .any(|row| row.key.id == "tyx5jpmnacu5o")
    );
    let key = Id {
        kind: Kind::Album,
        id: "tyx5jpmnacu5o".into(),
    };
    let album = detail(
        &app,
        DetailRequest {
            sequence: 5,
            generation: 2,
            key: key.clone(),
            cursor: None,
            retry: false,
        },
    )
    .await
    .unwrap();
    assert!(album.group.error.is_none(), "{:?}", album.group.error);
    assert_eq!(album.group.count, 12);
    assert!(
        album
            .group
            .rows
            .windows(2)
            .all(|window| (window[0].disc, window[0].number) <= (window[1].disc, window[1].number))
    );
    assert!(
        album
            .group
            .rows
            .iter()
            .any(|row| row.explicit == Some(false))
    );
    let prepared = prepare(&app, serde_json::from_value(json!({
        "generation":2,"category":"track","detail":key,"wholeRelease":true,"selected":[],"destination":"bookmarks"
    })).unwrap()).unwrap();
    assert_eq!(prepared.count, 1);
    let report = commit(&app, prepared.token.unwrap()).unwrap();
    assert_eq!(report.accepted, [key]);
    assert_eq!(app.storage.search_scores().unwrap().1, 1);
    assert!(clear_history(&app).is_ok());
    assert_eq!(app.storage.search_scores().unwrap().1, 0);
    assert_eq!(app.state().bookmarks.len(), 1);
    let result = query(&app, settings("beyonce", 6, Kind::Artist))
        .await
        .unwrap();
    assert_eq!(result.groups[&Kind::Artist].rows[0].title, "Beyoncé");
    let mut filtered = settings("beyonce", 7, Kind::Album);
    filtered.action = Action::Filter;
    filtered.genres = vec![80];
    let filtered = query(&app, filtered).await.unwrap();
    let releases = &filtered.groups[&Kind::Album];
    assert!(releases.error.is_none());
    assert!(
        releases
            .rows
            .iter()
            .all(|row| genre_matches(&HashSet::from([80]), row.genre_id))
    );
    assert!(releases.cursor.is_some());
    println!(
        "beyonce Jazz: {} eligible releases, more provider candidates={}",
        releases.count,
        releases.cursor.is_some()
    );
    for name in ["suonelo.sqlite3", "suonelo.sqlite3-wal"] {
        if let Ok(bytes) = std::fs::read(dir.path().join("data").join(name)) {
            assert!(!bytes.windows(12).any(|window| window == b"petal ariana"));
        }
    }
    app.shutdown().await;
}

#[test]
fn snapshot_groups_serialize_expected_kind_keys() {
    let catalog = Catalog::new(
        7,
        "test".into(),
        rank::words("test"),
        HashSet::new(),
        Sort::Relevance,
    );
    let json_val = serde_json::to_value(catalog.snapshot(&Scores::new(), 0, None)).unwrap();
    let groups = json_val["groups"].as_object().unwrap();
    assert_eq!(groups.len(), 3);
    assert!(groups.contains_key("album"));
    assert!(groups.contains_key("track"));
    assert!(groups.contains_key("artist"));
}

#[test]
fn recent_normalization_ascii_fast_path_preserves_control_and_unicode_rules() {
    assert_eq!(
        recent::normalize_recent_query("  Blue Train  "),
        Some(("blue train".into(), "Blue Train".into()))
    );
    assert_eq!(recent::normalize_recent_query(" \x07\n "), None);
    let long = format!("  {}  ", "aB".repeat(300));
    let (key, display) = recent::normalize_recent_query(&long).unwrap();
    assert_eq!(display.len(), 512);
    assert_eq!(key, display.to_ascii_lowercase());
    assert_eq!(
        recent::normalize_recent_query("  Cafe\u{0301}  "),
        Some(("caf\u{00e9}".into(), "Caf\u{00e9}".into()))
    );
}
