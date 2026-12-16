use super::queue_with;
use crate::{
    app::App,
    data_folder::StorageReadiness,
    lifecycle::{Phase, PowerEvent, service},
    qobuz::{Credentials, QobuzError},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn fixture() -> (tempfile::TempDir, Arc<App>, Credentials) {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    let account = Credentials::default();
    {
        let mut state = app.state();
        state.account = Some(account.clone());
        state.account_epoch = 7;
        state.fingerprint = Some("verified-account".into());
    }
    (directory, app, account)
}

#[tokio::test]
async fn unready_wake_keeps_ui_usable_then_live_validation_reopens_queue_once() {
    let (_directory, app, account) = fixture();
    let ready = app.state().readiness.clone();
    app.lifecycle.notify(PowerEvent::Suspend);
    service::suspend(&app, 1).await;
    app.state().readiness = StorageReadiness::NeedsInitialChoice;
    app.lifecycle.notify(PowerEvent::Resume);
    service::resume(&app, 1).await;
    assert_eq!(app.lifecycle.snapshot().phase, Phase::Awake);
    assert!(app.state().queue.suspended);
    assert!(!app.lifecycle.queue_ready(7));
    app.state().readiness = ready;
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    let calls = AtomicUsize::new(0);
    queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account,
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Ok("42".into()) }
        },
    )
    .await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(app.lifecycle.queue_ready(7));
    let scheduler = tokio::spawn(crate::queue::scheduler(app.clone()));
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.state().queue.suspended {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.shutdown().await;
    scheduler.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn transient_offline_wake_is_bounded_and_retains_the_live_account() {
    let (_directory, app, account) = fixture();
    app.lifecycle.notify(PowerEvent::Suspend);
    service::suspend(&app, 1).await;
    app.lifecycle.notify(PowerEvent::Resume);
    service::resume(&app, 1).await;
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    let calls = AtomicUsize::new(0);
    queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account.clone(),
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            async {
                Err(QobuzError {
                    code: "network",
                    message: "Offline fixture".into(),
                    retryable: true,
                })
            }
        },
    )
    .await;
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert!(!app.lifecycle.queue_ready(7));
    assert!(app.state().queue.suspended);
    assert!(
        app.state().account.as_ref() == Some(&account),
        "transient failure must retain the live credentials"
    );
    assert!(app.qobuz.recovery_status(Some(&account)).retry_connection);
    app.shutdown().await;
}

#[tokio::test]
async fn late_resume_and_late_identity_reply_cannot_mutate_a_new_cycle_or_account() {
    let (_directory, app, account) = fixture();
    app.lifecycle.notify(PowerEvent::Suspend);
    service::suspend(&app, 1).await;
    app.lifecycle.notify(PowerEvent::Resume);
    app.lifecycle.notify(PowerEvent::Suspend);
    service::resume(&app, 1).await;
    assert_eq!(app.lifecycle.snapshot().cycle, 2);
    assert_eq!(app.lifecycle.snapshot().phase, Phase::Suspending);
    assert!(app.state().queue.suspended);
    app.lifecycle.notify(PowerEvent::Resume);
    service::resume(&app, 2).await;
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    app.state().account_epoch = 8;
    queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account,
        || async { Ok("42".into()) },
    )
    .await;
    assert!(!app.lifecycle.queue_ready(8));
    assert!(app.state().queue.suspended);
    app.shutdown().await;
}

async fn wake(app: &Arc<App>) {
    app.lifecycle.notify(PowerEvent::Suspend);
    service::suspend(app, 1).await;
    app.lifecycle.notify(PowerEvent::Resume);
    service::resume(app, 1).await;
}

fn network_error() -> QobuzError {
    QobuzError {
        code: "network",
        message: "Held probe failed".into(),
        retryable: true,
    }
}

#[tokio::test(start_paused = true)]
async fn manual_retry_coalesces_live_probe_and_allows_retry_after_exhaustion() {
    let (_directory, app, account) = fixture();
    wake(&app).await;
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let provider_calls = calls.clone();
    let provider_release = release.clone();
    let running = tokio::spawn(queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account.clone(),
        move || {
            let call = provider_calls.fetch_add(1, Ordering::Relaxed);
            let release = provider_release.clone();
            async move {
                if call == 0 {
                    release.notified().await;
                }
                Err(network_error())
            }
        },
    ));
    while calls.load(Ordering::Relaxed) == 0 {
        tokio::task::yield_now().await;
    }
    app.qobuz
        .recovery()
        .rate_limited_host("cooldown.fixture", Some("120"));
    let cooldown = app.qobuz.recovery().next_deadline();
    app.retry_connection().unwrap();
    assert_eq!(app.qobuz.recovery().next_deadline(), cooldown);
    assert!(
        app.lifecycle.begin_queue_probe(7).is_none(),
        "live probe must be coalesced"
    );
    assert!(app.lifecycle.admission().is_some(), "UI stays usable");
    release.notify_one();
    running.await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert!(!app.lifecycle.queue_ready(7));
    assert!(app.qobuz.recovery_status(Some(&account)).retry_connection);
    assert!(
        app.lifecycle.begin_queue_probe(7).is_none(),
        "failure must await explicit retry"
    );
    app.retry_connection().unwrap();
    let retry = app.lifecycle.begin_queue_probe(7).unwrap();
    queue_with(
        app.clone(),
        retry,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account.clone(),
        || async { Ok("42".into()) },
    )
    .await;
    assert!(app.lifecycle.queue_ready(7));
    assert!(!app.qobuz.recovery_status(Some(&account)).retry_connection);
    assert!(
        app.lifecycle.begin_queue_probe(7).is_none(),
        "admission opens once"
    );
    assert!(app.state().account.as_ref() == Some(&account));
    assert_eq!(app.state().account_epoch, 7);
    app.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn externally_approved_admission_ignores_held_success_network_and_invalid_token_replies() {
    for outcome in [
        Ok("42".to_owned()),
        Err(network_error()),
        Err(QobuzError {
            code: "invalid_token",
            message: "Old token reply".into(),
            retryable: false,
        }),
    ] {
        let (_directory, app, account) = fixture();
        wake(&app).await;
        let admission = app.lifecycle.begin_queue_probe(7).unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let provider_release = release.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let provider_calls = calls.clone();
        let running = tokio::spawn(queue_with(
            app.clone(),
            admission,
            7,
            Some("verified-account".into()),
            Some("42".into()),
            account.clone(),
            move || {
                provider_calls.fetch_add(1, Ordering::Relaxed);
                let release = provider_release.clone();
                let outcome = outcome.clone();
                async move {
                    release.notified().await;
                    outcome
                }
            },
        ));
        while calls.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }
        app.retry_connection().unwrap();
        assert!(app.lifecycle.begin_queue_probe(7).is_none());
        assert!(app.lifecycle.approve_queue(1, 7));
        let revision = app.state().queue.revision();
        release.notify_one();
        running.await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(app.lifecycle.queue_ready(7));
        assert!(!app.qobuz.recovery_status(Some(&account)).retry_connection);
        assert_eq!(app.state().queue.revision(), revision);
        assert!(app.state().account.as_ref() == Some(&account));
        assert_eq!(app.state().account_epoch, 7);
        app.shutdown().await;
    }
}

#[tokio::test]
async fn current_probe_invalid_token_still_rejects_the_matching_account() {
    let (_directory, app, account) = fixture();
    wake(&app).await;
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account,
        || async {
            Err(QobuzError {
                code: "invalid_token",
                message: "Rejected current token".into(),
                retryable: false,
            })
        },
    )
    .await;
    assert!(app.state().account.is_none());
    assert_eq!(app.state().account_epoch, 8);
    assert_eq!(
        app.state().account_error.as_ref().unwrap().code,
        "invalid_token"
    );
    assert!(!app.lifecycle.queue_ready(8));
    app.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn non_retryable_error_exhausts_immediately_and_ignores_host_cooldowns() {
    let (_directory, app, account) = fixture();
    wake(&app).await;
    app.qobuz
        .recovery()
        .rate_limited_host("cdn.fixture", Some("120"));
    let start = tokio::time::Instant::now();
    let admission = app.lifecycle.begin_queue_probe(7).unwrap();
    let calls = AtomicUsize::new(0);
    queue_with(
        app.clone(),
        admission,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account.clone(),
        || {
            calls.fetch_add(1, Ordering::Relaxed);
            async {
                Err(QobuzError {
                    code: "missing_entitlement",
                    message: "No streaming access".into(),
                    retryable: false,
                })
            }
        },
    )
    .await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!app.lifecycle.queue_ready(7));
    assert!(app.state().account.as_ref() == Some(&account));
    assert!(app.qobuz.recovery_status(Some(&account)).retry_connection);

    app.retry_connection().unwrap();
    let retry_start = tokio::time::Instant::now();
    let retry = app.lifecycle.begin_queue_probe(7).unwrap();
    let retry_calls = AtomicUsize::new(0);
    queue_with(
        app.clone(),
        retry,
        7,
        Some("verified-account".into()),
        Some("42".into()),
        account,
        || {
            retry_calls.fetch_add(1, Ordering::Relaxed);
            async { Err(network_error()) }
        },
    )
    .await;
    assert_eq!(retry_calls.load(Ordering::Relaxed), 3);
    assert!(
        retry_start.elapsed() < Duration::from_secs(15),
        "unrelated media host cooldown must not delay account wake probe"
    );
    app.shutdown().await;
}

#[tokio::test]
async fn stale_suspend_after_rapid_resume_does_not_suspend_queue() {
    let (_directory, app, _account) = fixture();
    app.lifecycle.notify(PowerEvent::Suspend);
    app.lifecycle.notify(PowerEvent::Resume);
    service::suspend(&app, 1).await;
    assert_eq!(app.lifecycle.snapshot().phase, Phase::Resuming);
    assert!(!app.state().queue.suspended);
    service::resume(&app, 1).await;
    assert_eq!(app.lifecycle.snapshot().phase, Phase::Awake);
    app.shutdown().await;
}
