use super::{Lifecycle, Phase, PowerEvent};

#[test]
fn duplicate_events_close_admission_once_and_never_revive_old_work() {
    let lifecycle = Lifecycle::default();
    let original = lifecycle.admission().unwrap();
    lifecycle.notify(PowerEvent::Suspend);
    lifecycle.notify(PowerEvent::Suspend);
    assert_eq!(lifecycle.snapshot().cycle, 1);
    assert!(original.cancel.is_cancelled());
    assert!(lifecycle.admission().is_none());
    lifecycle.suspended(1);
    lifecycle.notify(PowerEvent::Resume);
    lifecycle.notify(PowerEvent::Resume);
    assert!(lifecycle.reopen(1));
    assert!(!lifecycle.reopen(1));
    assert!(lifecycle.current(1));
    assert!(!lifecycle.current(original.cycle));
    assert!(original.cancel.is_cancelled());
}

#[test]
fn late_resume_cannot_reopen_a_newer_suspend_cycle() {
    let lifecycle = Lifecycle::default();
    lifecycle.notify(PowerEvent::Suspend);
    lifecycle.notify(PowerEvent::Resume);
    lifecycle.notify(PowerEvent::Suspend);
    assert_eq!(lifecycle.snapshot().cycle, 2);
    assert!(!lifecycle.reopen(1));
    lifecycle.suspended(1);
    assert_eq!(lifecycle.snapshot().phase, Phase::Suspending);
    lifecycle.notify(PowerEvent::Resume);
    assert!(lifecycle.reopen(2));
}

#[tokio::test]
async fn admission_wait_parks_until_a_real_wake_notification() {
    let lifecycle = Lifecycle::default();
    let stop = tokio_util::sync::CancellationToken::new();
    lifecycle.notify(PowerEvent::Suspend);
    let waiting = lifecycle.wait_awake(&stop);
    tokio::pin!(waiting);
    assert!(futures_util::poll!(&mut waiting).is_pending());
    lifecycle.notify(PowerEvent::Resume);
    assert!(lifecycle.reopen(1));
    assert_eq!(waiting.await.unwrap().cycle, 1);
}

#[test]
fn wake_requires_live_account_approval_while_global_admission_remains_usable() {
    let lifecycle = Lifecycle::default();
    lifecycle.notify(PowerEvent::Suspend);
    lifecycle.notify(PowerEvent::Resume);
    assert!(lifecycle.reopen(1));
    assert!(lifecycle.admission().is_some());
    assert!(!lifecycle.queue_ready(7));
    assert!(lifecycle.begin_queue_probe(7).is_some());
    assert!(lifecycle.begin_queue_probe(7).is_none());
    assert!(lifecycle.approve_queue(1, 7));
    assert!(lifecycle.queue_ready(7));
    assert!(!lifecycle.queue_ready(8));
    lifecycle.notify(PowerEvent::Suspend);
    assert!(!lifecycle.approve_queue(1, 7));
}

#[tokio::test]
async fn completed_bound_work_retires_all_linkers_without_sleep_or_shutdown() {
    let lifecycle = Lifecycle::default();
    let tasks = tokio_util::task::TaskTracker::new();
    let stop = tokio_util::sync::CancellationToken::new();
    for _ in 0..1_000 {
        let parent = tokio_util::sync::CancellationToken::new();
        let (_, cancel) = lifecycle.bind(&parent, &stop, &tasks).unwrap();
        let _done = cancel.drop_guard();
    }
    tasks.close();
    tokio::time::timeout(std::time::Duration::from_secs(2), tasks.wait())
        .await
        .unwrap();
    assert_eq!(tasks.len(), 0);
    assert!(!stop.is_cancelled());
    assert!(lifecycle.admission().is_some());
}

#[test]
fn hiding_only_cancels_speculation_and_preserves_user_work() {
    let lifecycle = Lifecycle::default();
    let audio = lifecycle.admission().unwrap();
    let artwork = lifecycle.speculative_admission().unwrap();
    lifecycle.set_visible(false);
    assert!(artwork.cancel.is_cancelled());
    assert!(!audio.cancel.is_cancelled());
    assert!(lifecycle.admission().is_some());
    assert!(lifecycle.speculative_admission().is_none());
    lifecycle.set_visible(true);
    assert!(lifecycle.speculative_admission().is_some());
    assert!(artwork.cancel.is_cancelled());
}

#[test]
fn clean_startup_is_ready_and_skips_redundant_probe() {
    let lifecycle = Lifecycle::default();
    assert_eq!(lifecycle.snapshot().cycle, 0);
    assert_eq!(lifecycle.snapshot().phase, Phase::Awake);
    assert!(lifecycle.queue_ready(0));
    assert!(lifecycle.queue_ready(42));
    assert!(lifecycle.begin_queue_probe(0).is_none());
    assert!(lifecycle.begin_queue_probe(42).is_none());
}
