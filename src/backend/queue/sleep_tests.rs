use super::{active_queue, track};
use crate::{
    app::App,
    lifecycle::PowerEvent,
    qobuz::ResolvedResource,
    queue::{
        FilePhase, Phase, Status,
        runner::{complete, update_job, update_result},
        scheduler::RunTask,
    },
    storage::DownloadMode,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

fn task(app: &Arc<App>) -> RunTask {
    let state = app.state();
    let job = &state.queue.jobs[&1];
    RunTask {
        id: 1,
        generation: job.generation,
        settings: job.settings.clone(),
        root: app.root.clone(),
        plan: Arc::new(ResolvedResource {
            title: "Sleep fixture".into(),
            edition: None,
            tracks: vec![track("1", "album", 1, 1)],
            thumbnail: None,
            thumbnail_url: None,
        }),
        cancel: job.cancel.clone(),
        audio: vec![0],
        audio_file_ids: HashMap::new(),
        only_file: None,
        account_epoch: state.account_epoch,
        lifecycle_cycle: 0,
        suspend: app.lifecycle.admission().unwrap().cancel,
        search_origin: false,
        kind: job.link.key.kind,
        replacement: None,
        mode: DownloadMode::Sequential,
    }
}

#[test]
fn suspended_attempt_preserves_completed_files_and_user_pause() {
    let mut queue = active_queue();
    let recovery = crate::recovery::Recovery::default();
    queue.set_user_pause(true, &recovery);
    let job = queue.jobs.get_mut(&1).unwrap();
    complete(
        &mut job.dto.files[0],
        "finished.flac".into(),
        None,
        Some(100),
    );
    let mut interrupted = job.dto.files[0].clone();
    interrupted.id = 2;
    interrupted.status = Status::Downloading;
    interrupted.received_bytes = 80;
    interrupted.phase = FilePhase::Transferring;
    job.dto.files.push(interrupted);
    queue.suspend();
    queue.finish_suspended(1);
    queue.resume();
    let job = &queue.jobs[&1];
    assert_eq!(job.dto.files[0].status, Status::Completed);
    assert_eq!(
        job.dto.files[0].path.as_deref(),
        Some(std::path::Path::new("finished.flac"))
    );
    assert_eq!(job.dto.files[1].status, Status::Queued);
    assert_eq!(job.dto.files[1].received_bytes, 0);
    assert!(
        job.dto.files[1]
            .reason
            .as_ref()
            .unwrap()
            .contains("restarting")
    );
    assert!(queue.user_paused);
    assert_eq!(job.generation, 1);
    assert!(!job.cancel.is_cancelled());
}

#[test]
fn user_cancel_wins_over_sleep_recovery() {
    let mut queue = active_queue();
    queue.suspend();
    queue.cancel(1, false).unwrap();
    queue.finish_suspended(1);
    queue.resume();
    assert_eq!(queue.jobs[&1].dto.status, Status::Cancelled);
    assert_eq!(queue.jobs[&1].phase, Phase::Finished);
    assert!(!queue.jobs[&1].running);
    assert!(!queue.pending());
}

#[tokio::test]
async fn cancelled_runner_finishing_during_suspend_releases_admission_and_close_state() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    app.state().queue = active_queue();
    let mut task = task(&app);
    Arc::make_mut(&mut task.plan).tracks.clear();
    task.audio.clear();
    let (retained, completed) = app.media.test_retained_source(&app.root, 1).await;
    app.state().queue.admitted.insert(1);
    app.qobuz.recovery().admit_media(1, true, 1);
    app.lifecycle.notify(PowerEvent::Suspend);
    app.state().queue.suspend();
    app.state().queue.cancel(1, false).unwrap();
    crate::queue::runner::run_job(app.clone(), crate::qobuz::Credentials::default(), task).await;
    {
        let state = app.state();
        assert_eq!(state.queue.jobs[&1].dto.status, Status::Cancelled);
        assert!(!state.queue.jobs[&1].running);
        assert!(state.queue.admitted.is_empty());
        assert!(!state.queue.close_summary().pending);
        assert!(
            !retained.exists(),
            "explicit cancel must discard retained source even during suspend"
        );
        assert!(
            completed.exists(),
            "finished output and receipt must survive cancellation"
        );
    }
    app.shutdown().await;
}

#[tokio::test]
async fn old_runner_finalization_after_wake_does_not_suspend_a_new_active_job() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    app.state().queue = active_queue();
    let mut old = task(&app);
    Arc::make_mut(&mut old.plan).tracks.clear();
    old.audio.clear();
    app.state().queue.admitted.insert(1);
    app.lifecycle.start(app.clone());
    app.lifecycle.notify(PowerEvent::Suspend);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !app.state().queue.suspended {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.lifecycle.notify(PowerEvent::Resume);
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.lifecycle.admission().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.lifecycle.approve_queue(1, 0);
    let new_cancel = {
        let mut state = app.state();
        state.queue.resume();
        let settings = state.settings.clone();
        state.queue.enqueue(
            vec![crate::qobuz::normalize_link("https://qobuz.com/album/2").unwrap()],
            &settings,
            "New work",
        );
        let job = state.queue.jobs.get_mut(&2).unwrap();
        job.phase = Phase::Active;
        job.running = true;
        job.dto.status = Status::Downloading;
        let cancel = job.cancel.clone();
        state.queue.admitted.insert(2);
        cancel
    };
    crate::queue::runner::run_job(app.clone(), crate::qobuz::Credentials::default(), old).await;
    {
        let state = app.state();
        assert!(!state.queue.suspended);
        assert!(!new_cancel.is_cancelled());
        assert_eq!(state.queue.jobs[&2].dto.status, Status::Downloading);
        assert!(state.queue.admitted.contains(&2));
        assert!(!state.queue.admitted.contains(&1));
    }
    app.shutdown().await;
}

#[tokio::test]
async fn only_verified_publication_can_settle_old_cycle_and_it_settles_once() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    app.state().queue = active_queue();
    let task = task(&app);
    app.lifecycle.notify(PowerEvent::Suspend);
    app.state().queue.suspend();
    assert!(update_job(&app, &task, |_| panic!("stale generic completion admitted")).is_none());
    assert!(
        update_result(&app, &task, Some(1), true, |job| complete(
            &mut job.dto.files[0],
            "receipt.flac".into(),
            None,
            Some(10)
        ))
        .is_some()
    );
    assert!(
        update_result(&app, &task, Some(1), true, |_| panic!(
            "publication settled twice"
        ))
        .is_none()
    );
    app.state().account_epoch += 1;
    assert!(
        update_result(&app, &task, Some(1), true, |_| panic!(
            "old account completion"
        ))
        .is_none()
    );
    app.shutdown().await;
}

#[test]
fn admitted_but_drive_or_connection_blocked_work_has_no_periodic_deadline() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    let mut queue = active_queue();
    queue.admitted.insert(1);
    let job = queue.jobs.get_mut(&1).unwrap();
    job.dto.drive_blocked = true;
    job.dto.files[0].status = Status::Retrying;
    job.dto.files[0].phase = FilePhase::Retrying;
    assert!(crate::queue::deadline::next(&app, &queue, Duration::from_secs(2)).is_none());
    app.meter.record(10);
    assert!(crate::queue::deadline::next(&app, &queue, Duration::from_secs(2)).is_some());
    queue.rate.record(Instant::now(), app.meter.drain());
    queue
        .rate
        .bytes_per_second(Instant::now() + Duration::from_secs(2));
    assert!(crate::queue::deadline::next(&app, &queue, Duration::from_secs(2)).is_none());
}

#[test]
fn native_channel_failure_reaches_recovery_and_unsubscribe_drops_registrations() {
    let mut queue = active_queue();
    let failed =
        tauri::ipc::Channel::new(|_| Err(std::io::Error::other("Disconnected fixture").into()));
    assert_eq!(
        queue.subscribe(failed).unwrap_err().code,
        "subscription_unavailable"
    );
    assert!(queue.channels.is_empty());
    let delivered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = delivered.clone();
    let channel = tauri::ipc::Channel::new(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    });
    let id = queue.subscribe(channel).unwrap();
    assert_eq!(queue.channels.len(), 1);
    queue.unsubscribe(id);
    let retired = delivered.load(std::sync::atomic::Ordering::Relaxed);
    queue.changed();
    assert_eq!(
        delivered.load(std::sync::atomic::Ordering::Relaxed),
        retired
    );
    assert!(queue.channels.is_empty());
}
