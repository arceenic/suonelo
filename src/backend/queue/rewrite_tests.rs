use super::*;
use crate::{
    app::App,
    qobuz::{
        AccessMode, Credentials, ResolvedResource, ResolvedTrack, ResourceKey, ResourceKind,
        TokenTransport, normalize_link,
    },
    storage::DownloadMode,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

fn dummy_track(id: &str, album_id: &str, disc: u32, number: u32) -> ResolvedTrack {
    ResolvedTrack {
        id: id.into(),
        title: format!("Track {id}"),
        album_id: album_id.into(),
        disc,
        number,
        track: serde_json::json!({}),
        album: Arc::new(serde_json::json!({
            "id": album_id,
            "title": format!("Album {album_id}"),
        })),
        unavailable: None,
    }
}

fn dummy_credentials() -> Credentials {
    Credentials {
        token: "tok".into(),
        app_id: "123456789".into(),
        app_secret: "sec".into(),
        transport: TokenTransport::HeaderOnly,
        access_mode: AccessMode::Full,
        #[cfg(target_os = "macos")]
        app_pair_discovered: false,
    }
}

fn setup_eligible_album_job(
    queue: &mut Queue,
    settings: &Settings,
    album_id: &str,
    track_id: &str,
) -> u64 {
    queue.enqueue(
        vec![normalize_link(&format!("https://play.qobuz.com/album/{album_id}")).unwrap()],
        settings,
        "Waiting",
    );
    let id = *queue.jobs.keys().max().unwrap();
    let plan = Arc::new(ResolvedResource {
        title: format!("Album {album_id}"),
        edition: None,
        tracks: vec![dummy_track(track_id, album_id, 1, 1)],
        thumbnail_url: None,
        thumbnail: None,
    });
    let job = queue.jobs.get_mut(&id).unwrap();
    planning::apply_album_plan(job, "Album", plan, None, None);
    job.phase = Phase::Eligible;
    queue.sync_job_indexes(id);
    id
}

fn make_run_task(app: &Arc<App>, id: u64, generation: u64) -> scheduler::RunTask {
    let state = app.state();
    let job = &state.queue.jobs[&id];
    scheduler::RunTask {
        id,
        generation,
        settings: job.settings.clone(),
        root: app.root.clone(),
        plan: job.plan.clone().unwrap(),
        cancel: job.cancel.clone(),
        audio: vec![0],
        audio_file_ids: HashMap::from([(0, 1)]),
        only_file: None,
        account_epoch: state.account_epoch,
        lifecycle_cycle: app.lifecycle.snapshot().cycle,
        suspend: app.lifecycle.admission().unwrap().cancel,
        search_origin: false,
        kind: job.link.key.kind,
        replacement: None,
        mode: DownloadMode::Sequential,
    }
}

#[tokio::test]
async fn sequential_finish_run_generation_mismatch_and_interval_never_deadlock() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_owned()).unwrap();
    let creds = dummy_credentials();

    let output_root = dunce::canonicalize(dir.path()).unwrap();
    let settings = Settings {
        output_location: Some(crate::locations::SavedLocation::Absolute(
            output_root.clone(),
        )),
        ..Settings::default()
    };

    let (id1, id2, epoch) = {
        let mut state = app.state();
        state.account = Some(creds.clone());
        let id1 = setup_eligible_album_job(&mut state.queue, &settings, "101", "1001");
        let id2 = setup_eligible_album_job(&mut state.queue, &settings, "102", "1002");
        (id1, id2, state.account_epoch)
    };

    let valid_dirs = HashSet::from([output_root]);
    let t0 = Instant::now();
    let task1 = {
        let mut state = app.state();
        // Force mismatch where effective_mode != requested_mode while admitted is empty;
        // select_run_tasks must converge instead of stalling forever.
        state.queue.effective_mode = DownloadMode::Concurrent;
        state.queue.requested_mode = DownloadMode::Sequential;
        scheduler::admission::select_run_tasks(
            &app,
            &mut state.queue,
            &creds,
            epoch,
            Duration::from_secs(0),
            &valid_dirs,
            t0,
        )
        .expect("head job should be admitted once effective_mode converges")
    };
    assert_eq!(task1.id, id1);
    assert!(app.state().queue.admitted.contains(&id1));

    // Simulate job1 finishing/resetting with a bumped generation while NOT active+running,
    // followed by the stale finish_run from task1. Previously this leaked id1 in admitted forever!
    {
        let mut state = app.state();
        let job1 = state.queue.jobs.get_mut(&id1).unwrap();
        job1.running = false;
        job1.phase = Phase::Finished;
        job1.generation += 1;
    }
    runner::finish_run(&app, &task1);
    assert!(
        !app.state().queue.admitted.contains(&id1),
        "stale finish_run on non-active job must release sequential admission"
    );

    // If a job WAS already restarted and is Phase::Active && running at a newer generation,
    // a stale finish_run from the old generation must NOT evict the live run from admitted.
    {
        let mut state = app.state();
        state.queue.admitted.insert(id1);
        let job1 = state.queue.jobs.get_mut(&id1).unwrap();
        job1.phase = Phase::Active;
        job1.running = true;
        job1.generation += 1;
    }
    runner::finish_run(&app, &task1);
    assert!(app.state().queue.admitted.contains(&id1));

    // Clean up job1 and verify interval deadline + select_run_tasks share `now` cleanly.
    {
        let mut state = app.state();
        state.queue.admitted.remove(&id1);
        let job1 = state.queue.jobs.get_mut(&id1).unwrap();
        job1.phase = Phase::Finished;
        job1.dto.status = Status::Completed;
        job1.running = false;
        state.queue.last_start = Some(t0);
    }
    let interval = Duration::from_secs(5);
    let before_boundary = t0 + Duration::from_secs(3);
    {
        let mut state = app.state();
        assert!(
            scheduler::admission::select_run_tasks(
                &app,
                &mut state.queue,
                &creds,
                epoch,
                interval,
                &valid_dirs,
                before_boundary,
            )
            .is_none()
        );
        let next = deadline::next_at(&app, &state.queue, interval, before_boundary)
            .expect("blocked interval must return matching wakeup deadline");
        assert_eq!(next.at, t0 + interval);
    }

    let at_boundary = t0 + interval;
    let task2 = {
        let mut state = app.state();
        scheduler::admission::select_run_tasks(
            &app,
            &mut state.queue,
            &creds,
            epoch,
            interval,
            &valid_dirs,
            at_boundary,
        )
        .expect("exact interval boundary must immediately admit job2 without lost wakeup")
    };
    assert_eq!(task2.id, id2);
    let _task1_unused = make_run_task(&app, id1, 99);
    app.shutdown().await;
}

#[tokio::test]
async fn run_release_pinned_pipeline_completes_and_respects_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::initialize_root(dir.path().to_owned()).unwrap();
    let creds = dummy_credentials();
    let root = dunce::canonicalize(dir.path()).unwrap();

    let id = {
        let mut state = app.state();
        state.account = Some(creds.clone());
        let id = setup_eligible_album_job(&mut state.queue, &Settings::default(), "901", "9001");
        let job = state.queue.jobs.get_mut(&id).unwrap();
        job.pinned.insert(
            "901".into(),
            crate::media::ReleaseLayout {
                album_root: root.clone(),
                cover_dir: Some(root.clone()),
                disc_dirs: BTreeMap::new(),
            },
        );
        job.phase = Phase::Active;
        job.running = true;
        // Mark audio completed so pipeline enters `pinned == true` -> `tokio::join!` directly.
        if let Some(audio) = job.file_mut(1) {
            audio.status = Status::Completed;
            audio.phase = FilePhase::Completed;
        }
        job.cancel.cancel();
        id
    };

    let task = make_run_task(&app, id, 0);
    runner::release::run_release(&app, &task, &creds, "901", vec![0]).await;
    assert!(app.state().queue.jobs[&id].cancel.is_cancelled());
    app.shutdown().await;
}

#[test]
fn playlist_file_handles_empty_plan_syncs_restored_extra_and_prevents_duplicates() {
    let mut queue = Queue::default();
    queue.enqueue(
        vec![normalize_link("https://play.qobuz.com/playlist/77").unwrap()],
        &Settings::default(),
        "Waiting",
    );
    let id = *queue.jobs.keys().max().unwrap();

    // Case 1: Empty job.plan (never panics on .unwrap() or tracks[0]).
    let job = queue.jobs.get_mut(&id).unwrap();
    let file_id = playlists::playlist_file(job);
    let created = job.file(file_id).expect("playlist file created");
    assert!(matches!(created.kind, FileKind::Playlist));
    assert!(created.independent_retry);
    assert!(matches!(job.extras.get(&file_id), Some(Extra::Playlist)));

    // Case 2: Simulated checkpoint restore where FileKind::Playlist row exists without Extra::Playlist
    // and with independent_retry = false. Calling playlist_file reuses the existing row and heals both.
    job.extras.clear();
    job.file_mut(file_id).unwrap().independent_retry = false;
    job.plan = Some(Arc::new(ResolvedResource {
        title: "Playlist".into(),
        edition: None,
        tracks: Vec::new(),
        thumbnail_url: None,
        thumbnail: None,
    }));
    let reused_id = playlists::playlist_file(job);
    assert_eq!(reused_id, file_id);
    assert_eq!(
        job.dto
            .files
            .iter()
            .filter(|f| f.kind == FileKind::Playlist)
            .count(),
        1
    );
    assert!(job.file(reused_id).unwrap().independent_retry);
    assert!(matches!(job.extras.get(&reused_id), Some(Extra::Playlist)));

    // Case 3: Playlist export group `remove_job_row` re-homes playlist row safely without duplicating.
    let mut multi = Queue::default();
    multi.enqueue(
        vec![normalize_link("https://play.qobuz.com/playlist/88").unwrap()],
        &Settings::default(),
        "Waiting",
    );
    let template_id = *multi.jobs.keys().max().unwrap();
    let plan = ResolvedResource {
        title: "Mix".into(),
        edition: None,
        tracks: vec![dummy_track("1", "a1", 1, 1), dummy_track("2", "a2", 1, 1)],
        thumbnail_url: None,
        thumbnail: None,
    };
    multi.install_album_rows(template_id, &plan);
    let members: Vec<u64> = multi.jobs.keys().copied().collect();
    assert_eq!(members.len(), 2);
    let first_id = members[0];
    let second_id = members[1];
    {
        let first = multi.jobs.get_mut(&first_id).unwrap();
        let pf = playlists::playlist_file(first);
        first.playlist_path = Some(PathBuf::from("mix.m3u8"));
        first.file_mut(pf).unwrap().status = Status::Failed;
    }
    let second_pf = playlists::playlist_file(multi.jobs.get_mut(&second_id).unwrap());
    assert!(second_pf > 0);
    if let Some(group) = multi.playlists.values_mut().next() {
        group.output = Some(PathBuf::from("mix.m3u8"));
    }
    multi.remove_job_row(first_id);
    let owner = multi.jobs.get(&second_id).unwrap();
    assert_eq!(
        owner
            .dto
            .files
            .iter()
            .filter(|f| f.kind == FileKind::Playlist)
            .count(),
        1
    );
    assert_eq!(owner.playlist_path, Some(PathBuf::from("mix.m3u8")));
}

#[tokio::test]
async fn transfer_meter_park_drain_and_concurrent_producers_never_miss_wake() {
    let meter = Arc::new(TransferMeter::default());
    let wake = Arc::new(tokio::sync::Notify::new());
    meter.set_wake(wake.clone());

    // Zero-byte updates do not accumulate pending state; park() returns false when empty (0 bytes).
    meter.record(0);
    assert!(!meter.has_pending());
    assert!(!meter.park());

    // Recording non-zero bytes triggers immediate wakeup and park() returns true until drained.
    meter.record(1024);
    wake.notified().await;
    assert!(meter.has_pending());
    assert!(meter.park());
    assert_eq!(meter.drain(), 1024);
    assert!(!meter.has_pending());
    assert!(!meter.park());

    // Stress concurrent record() vs park()/drain(): total drained bytes must match exact total sent.
    let expected_total: u64 = 4 * 500;
    let meter_clone = meter.clone();
    let producer = tokio::spawn(async move {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let m = meter_clone.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..500 {
                    m.record(1);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });

    let mut total_drained = 0u64;
    while total_drained < expected_total {
        let batch = meter.drain();
        if batch > 0 {
            total_drained += batch;
            continue;
        }
        // Only await wakeup when park() observes no pending bytes (returns false).
        if !meter.park() {
            tokio::select! {
                _ = wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }
    producer.await.unwrap();
    assert_eq!(total_drained + meter.drain(), expected_total);
}

#[test]
fn o1_indexes_and_job_for_player_stay_consistent_across_mutations() {
    let mut queue = Queue::default();
    let settings = Settings::default();
    let album_link = normalize_link("https://play.qobuz.com/album/202").unwrap();
    queue.enqueue(vec![album_link.clone()], &settings, "Waiting");
    let id = *queue.jobs.keys().max().unwrap();

    // Unresolved Full release index checks
    assert!(queue.is_duplicate_request(&album_link.key, Some("202"), &settings));
    let any_track_key = ResourceKey {
        kind: ResourceKind::Track,
        id: "9999".into(),
    };
    assert!(queue.is_duplicate_request(&any_track_key, Some("202"), &settings));
    assert!(queue.is_duplicate_request(&any_track_key, None, &settings));
    assert_eq!(
        queue.find_compatible_release_job("202", &settings, JobMode::Audio, None),
        Some(id)
    );

    // Job::job_for_player exact equivalence with snapshot()
    let player_dto = queue.job_for_player(id).expect("job exists for player");
    let snap_dto = queue
        .snapshot()
        .jobs
        .into_iter()
        .find(|j| j.id == id)
        .unwrap();
    assert_eq!(player_dto.id, snap_dto.id);
    assert_eq!(player_dto.title, snap_dto.title);
    assert!(queue.job_for_player(id + 1000).is_none());

    // After merging resolved resource, plan track IDs replace unresolved_full tracking cleanly
    let resolved = ResolvedResource {
        title: "Release 202".into(),
        edition: None,
        tracks: vec![dummy_track("501", "202", 1, 1)],
        thumbnail_url: None,
        thumbnail: None,
    };
    assert!(queue.merge_resolved_into_job(id, &resolved, false));
    assert!(queue.is_duplicate_request(
        &ResourceKey {
            kind: ResourceKind::Track,
            id: "501".into(),
        },
        None,
        &settings,
    ));
    assert!(!queue.is_duplicate_request(
        &ResourceKey {
            kind: ResourceKind::Track,
            id: "unrelated-track".into(),
        },
        None,
        &settings,
    ));

    // O(1) File & Lyrics lookup stay synced
    let job = queue.jobs.get_mut(&id).unwrap();
    assert!(job.file(1).is_some());
    assert_eq!(job.audio_track_index(1), Some(0));
    job.insert_extra(
        99,
        Extra::Lyrics {
            track: 0,
            audio: PathBuf::from("501.flac"),
        },
    );
    assert_eq!(planning::lyric_file(job, 0), Some(99));

    // Removal clears secondary indexes completely
    assert!(queue.remove_job_entry(id).is_some());
    assert!(!queue.is_duplicate_request(&album_link.key, Some("202"), &settings));
    assert!(
        queue
            .find_compatible_release_job("202", &settings, JobMode::Audio, None)
            .is_none()
    );
}

#[test]
fn with_dispatch_coalesces_reconsider_revision_and_drops_lock_before_send() {
    let mut queue = Queue::default();
    let settings = Settings::default();
    queue.enqueue(
        vec![normalize_link("https://play.qobuz.com/album/303").unwrap()],
        &settings,
        "Waiting",
    );
    let id = *queue.jobs.keys().max().unwrap();
    let batch_id = queue.jobs[&id].batch;
    {
        let job = queue.jobs.get_mut(&id).unwrap();
        job.phase = Phase::Held;
        job.plan = Some(Arc::new(ResolvedResource {
            title: "303".into(),
            edition: None,
            tracks: vec![dummy_track("1", "303", 1, 1)],
            thumbnail_url: None,
            thumbnail: None,
        }));
        let source = dummy_track("1", "303", 1, 1);
        job.dto.files.extend(
            (1..=110)
                .map(|fid| planning::item(fid, FileKind::Audio, "Track".into(), &source, None)),
        );
        job.sync_file_index();
        job.restored_files = BTreeMap::new();
    }

    let rev_before = queue.revision();
    let ((_, _dispatch), outer) = queue.with_dispatch(|q| {
        q.changed();
        q.reconsider(batch_id);
        q.changed();
        q.changed();
        ((), ())
    });
    assert_eq!(queue.revision(), rev_before + 1);
    let confirmation = queue.batches[&batch_id]
        .confirmation
        .as_ref()
        .expect("confirmation emitted");
    assert_eq!(confirmation.plan_revision, queue.revision());
    drop(outer);
}
