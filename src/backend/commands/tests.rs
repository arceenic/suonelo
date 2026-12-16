use super::settings::save_settings_patch;
use super::system::{ConfirmationRequired, close_confirmation};
use crate::{
    app::{App, Destination},
    storage::{MaxConnections, SettingsPatch},
};

#[test]
fn failed_settings_write_preserves_the_saved_and_live_limit() {
    let root = tempfile::tempdir().unwrap();
    let app = App::initialize_root(root.path().to_owned()).unwrap();
    let mut state = app.state();
    app.storage.save_settings(&state.settings).unwrap();
    let db = app.storage.open().unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_settings BEFORE UPDATE ON settings
         BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
    )
    .unwrap();
    let before = state.queue.snapshot();
    let expected_revision = state.settings.revision;
    let mut patch = SettingsPatch::default();
    patch.max_connections = Some(MaxConnections::Count(8));
    assert!(save_settings_patch(&app, &mut state, expected_revision, patch, true).is_err());
    assert_eq!(state.settings.revision, expected_revision);
    assert_eq!(state.settings.max_connections, MaxConnections::Count(1));
    let after = state.queue.snapshot();
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.live_limit, before.live_limit);
    let saved: String = db
        .query_row("SELECT value FROM settings WHERE id=1", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&saved).unwrap()["maxConnections"],
        1
    );
}

#[tokio::test]
async fn confirm_exit_on_pending_gates_close_confirmation_and_shutdown_clears_queue() {
    let root = tempfile::tempdir().unwrap();
    let app = App::initialize_root(root.path().to_owned()).unwrap();
    assert_eq!(
        close_confirmation(&app.state()),
        ConfirmationRequired {
            requires_confirmation: false,
            active_jobs: 0,
            queued_jobs: 0,
            active_transfers: 0,
        }
    );

    app.submit(
        "https://open.qobuz.com/album/0886443927087".into(),
        Destination::Downloads,
    )
    .unwrap();
    let prompt = close_confirmation(&app.state());
    assert!(prompt.requires_confirmation);
    assert_eq!(prompt.queued_jobs, 1);
    assert_eq!(prompt.active_jobs, 0);

    {
        let mut state = app.state();
        let expected = state.settings.revision;
        let mut patch = SettingsPatch::default();
        patch.confirm_exit_on_pending = Some(false);
        save_settings_patch(&app, &mut state, expected, patch, false).unwrap();
    }
    let suppressed = close_confirmation(&app.state());
    assert!(!suppressed.requires_confirmation);
    assert_eq!(suppressed.queued_jobs, 1);

    app.shutdown().await;
    assert!(!app.state().queue.pending());
}

#[tokio::test]
async fn account_stop_player_if_active_offloads_off_async_worker_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let app = App::initialize_root(root.path().to_owned()).unwrap();
    super::account::stop_player_if_active(app.clone())
        .await
        .unwrap();
    app.shutdown().await;
}
