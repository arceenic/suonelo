use super::*;
use super::{
    api::WorkerStep,
    cooldown::{cooldown_deadline, seconds_left},
};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[test]
fn recovery_uses_only_requests_from_the_current_step() {
    let mut step = WorkerStep::default();
    step.finish(0, ApiOutcome::TimedOut);
    assert_eq!(step.cap, Some(2));
    step.finish(0, ApiOutcome::TimedOut);
    assert_eq!(step.cap, Some(2));
    step.finish(1, ApiOutcome::TimedOut);
    assert_eq!(step.cap, Some(1));
    for expected in [Some(2), Some(4), None] {
        let epoch = step.epoch;
        for _ in 0..3 {
            step.finish(epoch, ApiOutcome::Success);
        }
        assert_eq!(step.cap, expected);
    }
}

#[test]
fn a_valid_retry_after_is_not_capped_at_five_minutes() {
    let mut fallback = 0;
    assert!(seconds_left(cooldown_deadline(Some("1800"), &mut fallback)).unwrap() >= 1799);
    assert!(seconds_left(cooldown_deadline(Some("garbage"), &mut fallback)).unwrap() >= 29);
    assert!(seconds_left(cooldown_deadline(None, &mut fallback)).unwrap() >= 59);
}

#[tokio::test(start_paused = true)]
async fn host_is_throttled_handles_case_expiry_and_zero_windows() {
    let recovery = Recovery::default();
    recovery.rate_limited_host("Play.Qobuz.Com", Some("10"));
    assert!(recovery.host_is_throttled("play.qobuz.com"));
    assert!(recovery.host_is_throttled(" PLAY.QOBUZ.COM "));
    assert!(!recovery.host_is_throttled(""));
    assert_eq!(recovery.status(None).cooldown_seconds, Some(10));

    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(!recovery.host_is_throttled("play.qobuz.com"));
    assert_eq!(recovery.status(None).cooldown_seconds, None);

    recovery.rate_limited_host("api.qobuz.com", Some("0"));
    assert!(!recovery.host_is_throttled("API.QOBUZ.COM"));
    assert_eq!(recovery.status(None).cooldown_seconds, None);

    let mut fallback = 0;
    let huge = cooldown_deadline(Some("18446744073709551615"), &mut fallback);
    assert_eq!(fallback, 0);
    assert!(seconds_left(huge).unwrap() >= 86_400);
}

#[test]
fn round_robin_skips_jobs_at_their_captured_cap() {
    let mut state = State::default();
    for (id, job) in [(1, 10), (2, 10), (3, 20), (4, 30)] {
        state.file_waiters.push_back(FileWaiter {
            id,
            job,
            limit: 1,
            host: "example.test".into(),
        });
    }
    assert_eq!(state.next_file(), Some(1));
    state.files_by_job.insert(10, 1);
    state.file_count = 1;
    assert_eq!(state.next_file(), Some(3));
    state.last_grant.insert(20, 2);
    assert_eq!(state.next_file(), Some(4));
    state.api_count = 1;
    state.step.cap = Some(2);
    assert_eq!(state.next_file(), None);
}

#[tokio::test]
async fn cooldown_admits_one_api_check_and_manual_retry_reopens_a_blocked_connection() {
    let recovery = Arc::new(Recovery::default());
    let first = recovery.request(10);
    first
        .acquire()
        .await
        .finish(ApiOutcome::RateLimited(Some("0")));
    let check = first.acquire().await;
    assert!(check.probing());
    let waiting = recovery.request(10);
    assert!(
        tokio::time::timeout(Duration::from_millis(15), waiting.acquire())
            .await
            .is_err()
    );
    check.finish(ApiOutcome::TimedOut);
    first.block_probe();
    assert!(recovery.status(Some(10)).retry_connection);
    assert!(
        tokio::time::timeout(Duration::from_millis(15), waiting.acquire())
            .await
            .is_err()
    );
    recovery.retry_connection();
    let check = waiting.acquire().await;
    assert!(check.probing());
    check.finish(ApiOutcome::Success);
    assert!(!recovery.status(Some(10)).retry_connection);
    assert!(!first.acquire().await.probing());
}

#[tokio::test]
async fn cancelled_transfer_waiters_release_their_place_without_using_a_slot() {
    let recovery = Arc::new(Recovery::default());
    let context = recovery.transfer(1, 0, 1, |_| {});
    let cancel = CancellationToken::new();
    let active = context.acquire("example.test", &cancel).await.unwrap();
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(context.acquire("example.test", &cancelled).await.is_none());
    assert!(recovery.lock_state().file_waiters.is_empty());
    drop(active);
    assert_eq!(recovery.lock_state().file_count, 0);
    assert!(context.acquire("example.test", &cancel).await.is_some());
}

#[tokio::test]
async fn eight_concurrent_jobs_can_fill_the_global_transfer_limit() {
    let recovery = Arc::new(Recovery::default());
    let cancel = CancellationToken::new();
    let mut permits = Vec::new();
    for job in 1..=8 {
        let context = recovery.transfer(job, 0, 1, |_| {});
        permits.push(context.acquire("example.test", &cancel).await.unwrap());
    }
    let ninth = recovery.transfer(9, 0, 1, |_| {});
    assert!(
        tokio::time::timeout(
            Duration::from_millis(15),
            ninth.acquire("example.test", &cancel)
        )
        .await
        .is_err()
    );
    permits.pop();
    assert!(ninth.acquire("example.test", &cancel).await.is_some());
}

#[tokio::test]
async fn existing_waiters_obey_live_raises_and_reductions_and_the_sequential_ceiling() {
    use futures_util::poll;
    use std::pin::pin;
    let recovery = Arc::new(Recovery::default());
    recovery.admit_media(1, true, 1);
    let transfer = recovery.transfer(1, 0, 1, |_| {});
    let cancel = CancellationToken::new();
    let first = transfer.acquire("example.test", &cancel).await.unwrap();
    let mut second = pin!(transfer.acquire("example.test", &cancel));
    assert!(poll!(&mut second).is_pending());
    recovery.update_media_limits(2);
    let second = second.await.unwrap();
    let mut third = pin!(transfer.acquire("example.test", &cancel));
    assert!(poll!(&mut third).is_pending());
    recovery.update_media_limits(1);
    drop(second);
    assert!(poll!(&mut third).is_pending());
    drop(first);
    let third = third.await.unwrap();
    recovery.update_media_limits(usize::MAX);
    let mut held = vec![third];
    while held.len() < SEQUENTIAL_MEDIA_LIMIT {
        held.push(transfer.acquire("example.test", &cancel).await.unwrap());
    }
    let mut excess = pin!(transfer.acquire("example.test", &cancel));
    assert!(poll!(&mut excess).is_pending());
    drop(held.pop());
    assert!(excess.await.is_some());
    drop(held);
    assert_eq!(recovery.lock_state().file_count, 0);
}

#[tokio::test]
async fn pause_invalidates_grants_and_resume_releases_existing_waiters() {
    use futures_util::poll;
    use std::pin::pin;
    let recovery = Arc::new(Recovery::default());
    recovery.admit_media(1, true, 1);
    let context = recovery.transfer(1, 0, 1, |_| {});
    let cancel = CancellationToken::new();
    let active = context.acquire("example.test", &cancel).await.unwrap();
    let signal = active.pause.clone();
    recovery.set_media_paused(true);
    assert!(signal.is_cancelled());
    drop(active);
    assert_eq!(recovery.lock_state().file_count, 0);
    let mut waiting = pin!(context.acquire("example.test", &cancel));
    assert!(poll!(&mut waiting).is_pending());
    assert!(!recovery.request(2).acquire().await.probing());
    recovery.set_media_paused(false);
    let resumed = waiting.await.unwrap();
    assert!(!resumed.pause.is_cancelled());
    assert!(signal.is_cancelled());
}

#[tokio::test]
async fn file_host_cooldowns_leave_other_hosts_and_accounts_eligible() {
    let recovery = Arc::new(Recovery::default());
    let context = recovery.transfer(1, 0, 8, |_| {});
    let cancel = CancellationToken::new();
    let file = context.acquire("limited.test", &cancel).await.unwrap();
    recovery.rate_limited_host("limited.test", Some("60"));
    drop(file);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(15),
            context.acquire("limited.test", &cancel)
        )
        .await
        .is_err()
    );
    assert!(context.acquire("other.test", &cancel).await.is_some());
    let account = recovery.request(1);
    account
        .acquire()
        .await
        .finish(ApiOutcome::RateLimited(Some("60")));
    let other = recovery.request(2);
    assert!(!other.acquire().await.probing());
    assert!(
        !recovery
            .lock_state()
            .file_waiters
            .iter()
            .any(|waiter| waiter.host == "limited.test")
    );
}

#[test]
fn http_date_waits_and_windows_drive_holds_keep_their_scope() {
    let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(1200));
    let mut fallback = 0;
    assert!(seconds_left(cooldown_deadline(Some(&date), &mut fallback)).unwrap() >= 1198);
    assert_eq!(fallback, 0);
    #[cfg(windows)]
    {
        let recovery = Arc::new(Recovery::default());
        let context = recovery.transfer(1, 0, 4, |_| {});
        context.disk_full(Path::new("C:\\Music\\file.flac"));
        assert_eq!(
            recovery.drive_blocked(Path::new("C:\\Other")),
            Some("C:".into())
        );
        assert_eq!(
            recovery.drive_blocked(Path::new(r"\\?\c:\Other")),
            Some("C:".into())
        );
        assert!(recovery.drive_blocked(Path::new("D:\\Music")).is_none());
        assert!(
            recovery
                .drive_blocked(Path::new("relative\\file.flac"))
                .is_none()
        );
        recovery.release_drive(Path::new("C:\\Music"));
        assert!(recovery.drive_blocked(Path::new("C:\\Other")).is_none());

        context.disk_full(Path::new(r"\\NAS\Media\Album\track.flac"));
        assert_eq!(
            recovery.drive_blocked(Path::new(r"\\?\UNC\nas\media\Other")),
            Some(r"\\nas\media".into())
        );
        recovery.release_drive(Path::new(r"\\nas\media"));
        assert!(recovery.drive_blocked(Path::new(r"\\NAS\Media")).is_none());
    }
    #[cfg(unix)]
    {
        let temp = tempfile::tempdir().unwrap();
        let recovery = Arc::new(Recovery::default());
        let context = recovery.transfer(1, 0, 4, |_| {});
        let file = temp.path().join("missing-subdir/track.flac");
        let other = temp.path().join("other-subdir");
        context.disk_full(&file);
        assert!(recovery.drive_blocked(&other).is_some());
        assert!(
            recovery
                .drive_blocked(Path::new("relative/track.flac"))
                .is_none()
        );
        recovery.release_drive(&other);
        assert!(recovery.drive_blocked(&file).is_none());
    }
}

#[test]
fn unix_mount_resolution_distinguishes_mounts_and_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sub = root.join("mnt/usb/music/album");
    let root_mount = root.join("mnt");
    let usb_mount = root.join("mnt/usb");
    let music_dir = root.join("mnt/usb/music");
    let dev_of = |p: &Path| {
        if p == music_dir || p == usb_mount || p == sub {
            Some(2065)
        } else if p == root_mount || p == root {
            Some(2049)
        } else {
            None
        }
    };
    let existing = volume::existing_ancestor(&sub.join("missing.flac"), |p| dev_of(p).is_some())
        .expect("existing ancestor");
    assert_eq!(existing, sub);
    assert_eq!(
        volume::unix_mount_point(&existing, dev_of),
        Some(usb_mount.to_string_lossy().into_owned())
    );
    let on_root = volume::existing_ancestor(&root_mount.join("local"), |p| dev_of(p).is_some())
        .expect("root ancestor");
    assert_eq!(
        volume::unix_mount_point(&on_root, dev_of),
        Some(root.to_string_lossy().into_owned())
    );
    assert_eq!(
        volume::existing_ancestor(Path::new("missing"), |_| false),
        None
    );
    assert_eq!(volume::unix_mount_point(&sub, |_| None), None);
}

#[cfg(windows)]
#[test]
fn windows_volume_resolves_prefixes_and_root_relative_paths_without_recursion() {
    assert_eq!(
        volume::windows_volume(Path::new(r"d:\Music\track.flac"), || None),
        Some("D:".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\\?\c:\Music"), || None),
        Some("C:".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\\SERVER\Share\Folder"), || None),
        Some(r"\\server\share".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\\?\UNC\SERVER\Share\Folder"), || None),
        Some(r"\\server\share".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\RootRelative\track.flac"), || {
            Some(PathBuf::from(r"e:\Workspace"))
        }),
        Some("E:".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\RootRelative\track.flac"), || {
            Some(PathBuf::from(r"\\NAS\Audio\sub"))
        }),
        Some(r"\\nas\audio".into())
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\RootRelative\track.flac"), || {
            Some(PathBuf::from(r"\also-root-relative"))
        }),
        None
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"\RootRelative\track.flac"), || None),
        None
    );
    assert_eq!(
        volume::windows_volume(Path::new(r"relative\track.flac"), || {
            Some(PathBuf::from(r"C:\Workspace"))
        }),
        None
    );
}

#[tokio::test(start_paused = true)]
async fn host_is_throttled_and_success_host_prune_stale_cooldown_entries() {
    let recovery = Arc::new(Recovery::default());
    recovery.rate_limited_host("CDN.Test", None);
    assert!(recovery.host_is_throttled("cdn.test"));
    tokio::time::advance(Duration::from_secs(30)).await;
    assert!(!recovery.host_is_throttled("cdn.test"));
    assert!(recovery.lock_state().hosts.contains_key("cdn.test"));

    let context = recovery.transfer(1, 0, 1, |_| {});
    let cancel = CancellationToken::new();
    let permit = context.acquire("cdn.test", &cancel).await.unwrap();
    permit.success_host(" CDN.TEST ");
    drop(permit);
    assert!(!recovery.lock_state().hosts.contains_key("cdn.test"));
    assert!(!recovery.host_is_throttled("   "));
}
