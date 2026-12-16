use super::*;
use fs2::FileExt;
use std::fs::{self, OpenOptions};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[test]
fn unavailable_power_service_does_not_prevent_normal_startup() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    app.install_power_with(|_| Err("Injected unavailable platform service".into()));
    assert!(app.power.lock().unwrap().is_none());
    assert!(app.state().ensure_ready().is_ok());
    assert!(app.bootstrap_dto().queue.jobs.is_empty());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn lock_path_io_error_is_storage_failure_before_database_open() {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path().join("data");
    crate::platform::paths::ensure_data_dir(&data, false).unwrap();
    std::fs::create_dir_all(data.join("session.lock")).unwrap();
    let error = App::initialize_root(directory.path().to_owned())
        .err()
        .unwrap();
    assert_eq!(
        error.code,
        if cfg!(target_os = "linux") {
            "profile_storage"
        } else {
            "portable_storage"
        }
    );
    assert!(!data.join("suonelo.sqlite3").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn pending_keychain_read_leaves_state_and_shutdown_responsive() {
    let directory = tempfile::tempdir().unwrap();
    let app =
        App::initialize_macos(directory.path().to_owned(), Some("keychain-startup-test")).unwrap();
    let fixture_path = directory.path().join("credentials.vault");
    let (started, worker_started) = tokio::sync::oneshot::channel();
    let (unblock, blocked) = std::sync::mpsc::channel();
    let startup_app = app.clone();
    let startup = tokio::spawn(async move {
        startup_app
            .restore_keychain(move |account| {
                assert_eq!(account, "qa:keychain-startup-test");
                started.send(()).unwrap();
                let _ = blocked.recv_timeout(Duration::from_secs(5));
                Vault::new(fixture_path)
            })
            .await
    });
    worker_started.await.unwrap();
    {
        let mut state = app.state();
        assert_eq!(state.account_status().state, "validating");
        assert_eq!(state.vault.reset().unwrap_err().code, "vault_loading");
        let save = state
            .vault
            .save(Credentials::default(), "123".into(), false);
        assert_eq!(save.unwrap_err().code, "vault_loading");
    }
    tokio::time::timeout(Duration::from_secs(1), app.shutdown())
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), startup).await;
    let _ = unblock.send(());
    assert!(!result.unwrap().unwrap());
    assert!(app.state().vault.is_loading());
}

#[test]
fn shared_session_lock_blocks_migration_before_any_database_change() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let data = root.join("data");
    crate::platform::paths::ensure_data_dir(&data, false).unwrap();
    let old = data.join("qbdlx.sqlite3");
    fs::write(&old, b"legacy profile must remain untouched").unwrap();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data.join("session.lock"))
        .unwrap();
    FileExt::try_lock_exclusive(&lock).unwrap();
    let error = App::initialize_root(root)
        .err()
        .expect("locked profile must be rejected");
    assert_eq!(error.code, "session_open");
    assert_eq!(
        fs::read(old).unwrap(),
        b"legacy profile must remain untouched"
    );
    assert!(!data.join("suonelo.sqlite3").exists());
    assert!(!data.join("suonelo-migration.json").exists());
}

#[tokio::test]
async fn import_preflight_and_invalid_quality_do_not_mutate_either_destination() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let app = App::initialize_root(root.clone()).unwrap();
    let good = "https://open.qobuz.com/album/import-one";
    let mixed = format!("{good}\nnot-a-url");
    assert!(
        app.submit_with_options(mixed.clone(), Destination::Downloads, Some(2), true)
            .is_err()
    );
    assert!(
        app.submit_with_options(mixed, Destination::Bookmarks, None, true)
            .is_err()
    );
    assert!(app.state().queue.snapshot().jobs.is_empty());
    assert!(app.state().bookmarks.is_empty());
    for tier in [0, 5, 255] {
        assert!(
            app.submit_with_options(good.into(), Destination::Downloads, Some(tier), false)
                .is_err()
        );
    }
    assert!(app.state().queue.snapshot().jobs.is_empty());

    let path = root.join("import.txt");
    fs::write(&path, good).unwrap();
    let inspected = crate::link_import::inspect_link_file(&path);
    assert!(inspected.valid);
    fs::write(&path, "https://open.qobuz.com/album/external-change").unwrap();
    let captured = inspected.content.unwrap();
    let report = app
        .submit_with_options(captured.clone(), Destination::Downloads, Some(2), true)
        .unwrap();
    assert_eq!(report.accepted, [good]);
    assert_eq!(app.state().settings.output.quality, 4);
    let bookmark_report = app
        .submit_with_options(captured, Destination::Bookmarks, Some(1), true)
        .unwrap();
    assert_eq!(bookmark_report.accepted, [good]);
    let (_, settings, bookmarks, _) = Storage::initialize(app.storage.path().unwrap()).unwrap();
    assert_eq!(settings.output.quality, 4);
    assert_eq!(bookmarks.len(), 1);
    assert_eq!(bookmarks.values().next().unwrap().dto.url, good);
    let duplicates = app
        .submit_with_options(good.into(), Destination::Downloads, None, true)
        .unwrap();
    assert!(duplicates.accepted.is_empty());
    assert_eq!(duplicates.duplicates, [good]);
    app.shutdown().await;
}

#[tokio::test]
async fn shutdown_releases_session_lock_and_keeps_media_client_uninitialized() {
    use crate::platform::fs_kind::{FsKind, SessionLock};

    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let data = root.join("data");
    let app = App::initialize_root(root.clone()).unwrap();
    assert!(!app.media.is_client_initialized());
    assert!(app.state().session_lock.is_some());
    assert_eq!(
        SessionLock::acquire(&data, FsKind::Local)
            .err()
            .unwrap()
            .code,
        "session_open"
    );

    // Shutdown releases session_lock even while `app: Arc<App>` remains alive.
    app.shutdown().await;
    assert!(app.state().session_lock.is_none());
    assert!(!app.media.is_client_initialized());
    assert!(SessionLock::acquire(&data, FsKind::Local).is_ok());
}
