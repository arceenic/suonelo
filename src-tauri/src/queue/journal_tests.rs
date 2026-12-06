use super::{Checkpoint, Queue};
use crate::{app::App, qobuz::normalize_link, storage::Settings};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn fixture() -> (tempfile::TempDir, Arc<App>) {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    {
        let mut state = app.state();
        state.fingerprint = Some("verified-fixture-account".into());
        let settings = state.settings.clone();
        state.queue.enqueue(
            vec![normalize_link("https://qobuz.com/album/123").unwrap()],
            &settings,
            "Waiting",
        );
    }
    (directory, app)
}

fn saved(app: &App) -> Option<Checkpoint> {
    app.storage.with_db(|db| {
        use rusqlite::OptionalExtension;
        let value: Option<String> = db.query_row("SELECT value FROM queue_checkpoints WHERE fingerprint='verified-fixture-account'", [], |row| row.get(0)).optional().unwrap();
        Ok(value.map(|value| serde_json::from_str(&value).unwrap()))
    }).unwrap()
}

#[tokio::test]
async fn older_captured_checkpoint_cannot_overwrite_a_later_user_cancel() {
    let (_directory, app) = fixture();
    let (entered, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    let storage = app.storage.clone();
    let holder = std::thread::spawn(move || {
        storage
            .with_db(|_| {
                entered.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
            .unwrap()
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let first_app = app.clone();
    let first = tokio::spawn(async move {
        first_app.checkpoint_queue().await;
    });
    let timeout = Instant::now() + Duration::from_secs(3);
    while app.state().queue.journal_dirty {
        assert!(Instant::now() < timeout);
        tokio::task::yield_now().await;
    }
    app.state().queue.cancel(1, false).unwrap();
    let second_app = app.clone();
    let second = tokio::spawn(async move {
        second_app.checkpoint_queue().await;
    });
    release.send(()).unwrap();
    holder.join().unwrap();
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(
        saved(&app).unwrap().jobs[0].dto.status,
        crate::queue::Status::Cancelled
    );
    app.shutdown().await;
}

#[tokio::test]
async fn clean_shutdown_and_late_writer_do_not_resurrect_queue_history() {
    let (_directory, app) = fixture();
    app.checkpoint_queue().await;
    assert!(saved(&app).is_some());
    // A rejected token/logout must not turn a clean exit into crash recovery.
    app.state().clear_account();
    app.storage
        .with_db(|db| {
            db.execute(
                "INSERT INTO queue_checkpoints VALUES ('unverified-other-account', '{}')",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    app.shutdown().await;
    app.storage.with_db(|db| {
        let remaining: i64 = db.query_row("SELECT COUNT(*) FROM queue_checkpoints WHERE fingerprint='unverified-other-account'", [], |row| row.get(0)).unwrap();
        assert_eq!(remaining, 1);
        Ok(())
    }).unwrap();
    {
        let mut state = app.state();
        state.fingerprint = Some("verified-fixture-account".into());
        state.queue.journal_dirty = true;
    }
    app.checkpoint_queue().await;
    assert!(saved(&app).is_none());
}

#[tokio::test]
async fn restore_rejects_wrong_account_and_a_queue_cleared_after_capture() {
    let (_directory, app) = fixture();
    app.checkpoint_queue().await;
    let revision = app.state().queue.revision;
    app.state().queue.clear_downloads();
    app.restore_queue(0, "verified-fixture-account".into(), revision)
        .await;
    assert!(app.state().queue.jobs.is_empty());
    let revision = app.state().queue.revision;
    app.restore_queue(0, "another-account".into(), revision)
        .await;
    assert!(app.state().queue.jobs.is_empty());
    app.shutdown().await;
}

#[test]
fn journal_keeps_pause_playlist_membership_and_original_row_ids() {
    let settings = Settings::default();
    let mut queue = Queue::new(&settings);
    queue.enqueue(
        vec![
            normalize_link("https://qobuz.com/album/123").unwrap(),
            normalize_link("https://qobuz.com/album/456").unwrap(),
        ],
        &settings,
        "Waiting",
    );
    queue.user_paused = true;
    queue.jobs.get_mut(&1).unwrap().row_order = (2, 1);
    queue.jobs.get_mut(&2).unwrap().row_order = (1, 0);
    queue.jobs.get_mut(&1).unwrap().playlist = Some(crate::queue::playlists::PlaylistMember {
        group: 10,
        positions: vec![4, 1],
    });
    let encoded = serde_json::to_string(&queue.checkpoint()).unwrap();
    assert!(!encoded.contains("token"));
    let mut restored = Queue::new(&settings);
    restored.restore(serde_json::from_str(&encoded).unwrap());
    assert_eq!(restored.jobs.keys().copied().collect::<Vec<_>>(), [1, 2]);
    assert!(restored.user_paused);
    assert_eq!(
        restored.jobs[&1].playlist.as_ref().unwrap().positions,
        [4, 1]
    );
    assert_eq!(restored.jobs[&2].link.key.id, "456");
}

#[test]
fn checkpoint_strips_query_credentials_and_restores_track_order_and_completed_rows() {
    use crate::{
        qobuz::{ResolvedResource, ResolvedTrack},
        queue::{
            Status,
            planning::{apply_album_plan, plan_file_rows},
            runner::complete,
        },
    };
    let settings = Settings::default();
    let mut queue = Queue::new(&settings);
    queue.enqueue(
        vec![
            normalize_link("https://qobuz.com/album/123?user_auth_token=must-not-persist").unwrap(),
        ],
        &settings,
        "Waiting",
    );
    let track = |id: &str| ResolvedTrack {
        id: id.into(),
        title: id.into(),
        album_id: "123".into(),
        disc: 1,
        number: 1,
        track: serde_json::json!({}),
        album: Arc::new(serde_json::json!({"title":"Fixture"})),
        unavailable: None,
    };
    let original = Arc::new(ResolvedResource {
        title: "Fixture".into(),
        edition: None,
        tracks: vec![track("2"), track("1")],
        thumbnail_url: None,
        thumbnail: None,
    });
    let job = queue.jobs.get_mut(&1).unwrap();
    plan_file_rows(job, &original);
    complete(
        &mut job.dto.files[0],
        "completed-2.flac".into(),
        None,
        Some(10),
    );
    job.plan = Some(original);
    let encoded = serde_json::to_string(&queue.checkpoint()).unwrap();
    assert!(!encoded.contains("must-not-persist"));
    let mut restored = Queue::new(&settings);
    restored.restore(serde_json::from_str(&encoded).unwrap());
    let reordered = Arc::new(ResolvedResource {
        title: "Fixture".into(),
        edition: None,
        tracks: vec![track("1"), track("2")],
        thumbnail_url: None,
        thumbnail: None,
    });
    let job = restored.jobs.get_mut(&1).unwrap();
    apply_album_plan(job, "Album", reordered, None, None);
    assert_eq!(job.plan.as_ref().unwrap().tracks[0].id, "2");
    assert_eq!(job.dto.files[0].status, Status::Completed);
    assert_eq!(
        job.paths.get(&0).unwrap(),
        std::path::Path::new("completed-2.flac")
    );
}
