use super::*;
use crate::{
    app::{App, Destination},
    locations::{BootstrapConfig, DataFolderMode},
    platform::fs_kind::{FsKind, SessionLock},
    storage::{DefaultHome, JournalPolicy, SettingsPatch, Storage},
};
use std::fs;

#[tokio::test]
async fn fresh_local_root_starts_needs_setup_and_selects_appdata() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dunce::canonicalize(dir.path()).unwrap();
    let app = App::initialize_from_local_root(local_root.clone(), None).unwrap();

    let initial = app.bootstrap_dto();
    assert_eq!(initial.data_folder.status, DataFolderStatus::NeedsSetup);
    assert_eq!(initial.data_folder.mode, None);
    assert_eq!(
        initial.data_folder.default_app_data_path,
        local_root.join("data").to_string_lossy()
    );
    assert_eq!(
        app.submit(
            "https://open.qobuz.com/album/0886443927087".into(),
            Destination::Downloads
        )
        .err()
        .unwrap()
        .code,
        "storage_not_ready"
    );

    select_initial(&app, DataFolderMode::AppData, None)
        .await
        .unwrap();
    let ready = app.bootstrap_dto();
    assert_eq!(ready.data_folder.status, DataFolderStatus::Ready);
    assert_eq!(ready.data_folder.mode, Some(DataFolderMode::AppData));
    assert!(local_root.join("data/suonelo.sqlite3").is_file());
    assert_eq!(
        BootstrapConfig::load(&local_root).unwrap(),
        Some(BootstrapConfig::app_data())
    );

    app.shutdown().await;
}

#[tokio::test]
async fn offline_custom_path_recovers_on_retry_and_supports_appdata_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let local_root = dunce::canonicalize(dir.path().join("local")).unwrap_or_else(|_| {
        fs::create_dir_all(dir.path().join("local")).unwrap();
        dunce::canonicalize(dir.path().join("local")).unwrap()
    });
    let custom_dir = dir.path().join("offline-mount").join("suonelo-data");
    BootstrapConfig::save(
        &local_root,
        &BootstrapConfig::custom(custom_dir.clone()).unwrap(),
    )
    .unwrap();

    let app = App::initialize_from_local_root(local_root.clone(), None).unwrap();
    open_startup_custom(&app, custom_dir.clone()).await;

    let offline = app.bootstrap_dto();
    assert_eq!(offline.data_folder.status, DataFolderStatus::Offline);
    assert_eq!(offline.data_folder.mode, Some(DataFolderMode::Custom));
    assert!(!custom_dir.exists());

    let retry_err = retry(&app).await.unwrap_err();
    assert_eq!(retry_err.code, "data_folder_offline");

    fs::create_dir_all(&custom_dir).unwrap();
    retry(&app).await.unwrap();
    let recovered = app.bootstrap_dto();
    assert_eq!(recovered.data_folder.status, DataFolderStatus::Ready);
    assert!(custom_dir.join("suonelo.sqlite3").is_file());

    // Offline startup can also fall back to AppData via select_initial.
    let second_root = dir.path().join("local2");
    fs::create_dir_all(&second_root).unwrap();
    let missing_dir = dir.path().join("still-missing").join("data");
    BootstrapConfig::save(
        &second_root,
        &BootstrapConfig::custom(missing_dir.clone()).unwrap(),
    )
    .unwrap();
    let app2 = App::initialize_from_local_root(second_root.clone(), None).unwrap();
    open_startup_custom(&app2, missing_dir).await;
    assert_eq!(
        app2.bootstrap_dto().data_folder.status,
        DataFolderStatus::Offline
    );
    select_initial(&app2, DataFolderMode::AppData, None)
        .await
        .unwrap();
    assert_eq!(
        app2.bootstrap_dto().data_folder.status,
        DataFolderStatus::Ready
    );
    assert_eq!(
        BootstrapConfig::load(&second_root).unwrap(),
        Some(BootstrapConfig::app_data())
    );

    app.shutdown().await;
    app2.shutdown().await;
}

#[tokio::test]
async fn relocate_preserves_vacuum_integrity_and_rejects_active_downloads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let app = App::initialize_root(root.clone()).unwrap();

    {
        let mut state = app.state();
        let mut patch = SettingsPatch::default();
        patch.default_home = Some(DefaultHome::Explore);
        patch.confirm_exit_on_pending = Some(false);
        let next = state.settings.apply(&app.root, patch).unwrap();
        app.storage.save_settings(&next).unwrap();
        state.settings = next;
    }
    app.submit(
        "https://open.qobuz.com/album/0886443927087".into(),
        Destination::Bookmarks,
    )
    .unwrap();
    app.submit(
        "https://open.qobuz.com/album/0886443927088".into(),
        Destination::Downloads,
    )
    .unwrap();
    {
        let mut state = app.state();
        let job_id = *state.queue.jobs.keys().next().unwrap();
        state.queue.mark_active_for_test(job_id);
    }

    let custom_dir = root.join("relocated-data");
    let busy = relocate(
        &app,
        DataFolderMode::Custom,
        Some(custom_dir.to_string_lossy().into_owned()),
    )
    .await
    .unwrap_err();
    assert_eq!(busy.code, "data_folder_busy");
    assert!(!custom_dir.join("suonelo.sqlite3").exists());

    app.state().queue.clear_downloads();
    {
        let mut state = app.state();
        let ids: Vec<u64> = state.queue.jobs.keys().copied().collect();
        for id in ids {
            let _ = state.queue.cancel(id, true);
        }
    }

    relocate(
        &app,
        DataFolderMode::Custom,
        Some(custom_dir.to_string_lossy().into_owned()),
    )
    .await
    .unwrap();

    let dto = app.bootstrap_dto().data_folder;
    assert_eq!(dto.status, DataFolderStatus::Ready);
    assert_eq!(dto.mode, Some(DataFolderMode::Custom));
    assert_eq!(dto.path, custom_dir.to_string_lossy());
    assert!(custom_dir.join("suonelo.sqlite3").is_file());
    assert_eq!(
        BootstrapConfig::load(&root).unwrap(),
        Some(BootstrapConfig::custom(custom_dir.clone()).unwrap())
    );

    // Old session.lock was released and new session.lock is held at relocated target.
    assert!(SessionLock::acquire(&root.join("data"), FsKind::Local).is_ok());
    assert_eq!(
        SessionLock::acquire(&custom_dir, FsKind::Local)
            .err()
            .unwrap()
            .code,
        "session_open"
    );

    // Relocated database retains settings and bookmarks intact.
    let (_, loaded_settings, loaded_bookmarks, _) =
        Storage::initialize_with_policy(custom_dir.join("suonelo.sqlite3"), JournalPolicy::Wal)
            .unwrap();
    assert_eq!(loaded_settings.default_home, DefaultHome::Explore);
    assert!(!loaded_settings.confirm_exit_on_pending);
    assert_eq!(loaded_bookmarks.len(), 1);

    app.shutdown().await;
}
