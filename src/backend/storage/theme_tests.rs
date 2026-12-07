use super::super::*;
use crate::media::LyricsMode;

fn save_fixture(store: &Storage, fields: serde_json::Value) {
    let mut value = serde_json::to_value(Settings::default()).unwrap();
    let settings = value.as_object_mut().unwrap();
    settings.remove("theme");
    settings.extend(fields.as_object().unwrap().clone());
    store.open().unwrap().execute(
        "INSERT INTO settings(id,value) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
        [value.to_string()],
    ).unwrap();
}

#[test]
fn connection_repairs_persist_once_and_keep_explicit_preferences() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("suonelo.sqlite3");
    let (store, fresh, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(fresh.max_connections, MaxConnections::Count(1));
    assert_eq!(fresh.download_mode, DownloadMode::Sequential);
    assert_eq!(fresh.output.lyrics_mode, LyricsMode::External);
    for (input, expected) in [(6, 4), (14, 8), (30, 16), (-3, 1), (1000, 1), (32, 32)] {
        save_fixture(
            &store,
            serde_json::json!({
                "revision": 9, "maxConnections": input, "downloadMode": "concurrent", "lyricsMode": "off",
                "tags": {"qobuzAlbumId": false, "qobuzTrackId": true}, "quality": 2,
            }),
        );
        for _ in 0..2 {
            let (_, saved, _, _) = Storage::initialize(path.clone()).unwrap();
            assert_eq!(
                saved.revision,
                if input == i32::from(expected) { 9 } else { 10 }
            );
            assert_eq!(saved.max_connections, MaxConnections::Count(expected));
            assert_eq!(saved.download_mode, DownloadMode::Concurrent);
            assert_eq!(saved.output.lyrics_mode, LyricsMode::Off);
            assert_eq!(saved.output.tags["qobuzAlbumId"], false);
            assert_eq!(saved.output.tags["qobuzTrackId"], true);
            assert_eq!(saved.output.quality, 2);
        }
    }
    let patch = serde_json::from_value(serde_json::json!({"maxConnections": 6})).unwrap();
    assert!(fresh.apply(folder.path(), patch).is_err());
}
#[test]
fn shared_theme_wins_and_invalid_shared_values_repair_once() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("suonelo.sqlite3");
    let (store, fresh, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(fresh.theme.as_deref(), Some("Suonelo"));
    assert!(matches!(fresh.appearance, Appearance::System));
    for (theme, expected, revision) in [
        (serde_json::json!("Vercel"), "Vercel", 9),
        (serde_json::json!("unknown"), "Suonelo", 10),
        (serde_json::Value::Null, "Suonelo", 10),
        (serde_json::json!(42), "Suonelo", 10),
    ] {
        save_fixture(
            &store,
            serde_json::json!({
                "theme":theme,"lightTheme":"Spotify","darkTheme":"Violet","revision":9,"maxConnections":1,
            }),
        );
        let (_, loaded, _, _) = Storage::initialize(path.clone()).unwrap();
        assert_eq!(loaded.theme.as_deref(), Some(expected));
        assert_eq!(loaded.revision, revision);
        assert_eq!(loaded.max_connections.limit(), 1);
        assert!(loaded.migrated_theme(8, true).unwrap().is_none());
        let (_, again, _, _) = Storage::initialize(path.clone()).unwrap();
        assert_eq!(again.revision, revision);
    }
}

#[test]
fn legacy_theme_conversion_is_revision_checked_and_preserves_other_settings() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("suonelo.sqlite3");
    let (store, ..) = Storage::initialize(path.clone()).unwrap();
    for (appearance, dark, light, legacy_dark, expected) in [
        (
            "light",
            false,
            serde_json::json!("Spotify"),
            serde_json::json!("Violet"),
            "Spotify",
        ),
        (
            "dark",
            true,
            serde_json::json!("Spotify"),
            serde_json::json!("Violet"),
            "Violet",
        ),
        (
            "system",
            false,
            serde_json::json!("Spotify"),
            serde_json::json!("Violet"),
            "Spotify",
        ),
        (
            "system",
            true,
            serde_json::json!("Spotify"),
            serde_json::json!("Violet"),
            "Violet",
        ),
        (
            "system",
            true,
            serde_json::json!("Spotify"),
            serde_json::json!("Spotify"),
            "Spotify",
        ),
        (
            "system",
            true,
            serde_json::json!("Spotify"),
            serde_json::json!(42),
            "Suonelo",
        ),
    ] {
        save_fixture(
            &store,
            serde_json::json!({
                "appearance":appearance,"lightTheme":light,"darkTheme":legacy_dark,"revision":9,
                "folderTemplate":"%artist%     %album name%","maxConnections":1,
            }),
        );
        let (_, loaded, _, _) = Storage::initialize(path.clone()).unwrap();
        assert!(loaded.theme.is_none());
        assert_eq!(
            loaded.migrated_theme(8, dark).err().unwrap().code,
            "settings_conflict"
        );
        let next = loaded.migrated_theme(9, dark).unwrap().unwrap();
        assert_eq!(next.theme.as_deref(), Some(expected));
        assert_eq!(serde_json::to_value(next.appearance).unwrap(), appearance);
        assert_eq!(next.output.folder_template, "%artist%     %album name%");
        assert_eq!(next.max_connections.limit(), 1);
        store.save_settings(&next).unwrap();
        let (_, restarted, _, _) = Storage::initialize(path.clone()).unwrap();
        assert_eq!(restarted.theme.as_deref(), Some(expected));
        assert_eq!(restarted.revision, 10);
        assert!(restarted.migrated_theme(9, !dark).unwrap().is_none());
    }

    save_fixture(
        &store,
        serde_json::json!({"appearance":"system","revision":9,"lightTheme":"Violet"}),
    );
    let (_, loaded, _, _) = Storage::initialize(path.clone()).unwrap();
    let next = loaded.migrated_theme(9, true).unwrap().unwrap();
    assert_eq!(next.theme.as_deref(), Some("Suonelo"));
    store.open().unwrap().execute_batch(
        "CREATE TRIGGER reject_theme BEFORE UPDATE ON settings BEGIN SELECT raise(ABORT, 'test failure'); END;"
    ).unwrap();
    assert!(store.save_settings(&next).is_err());
    let (_, after_failure, _, _) = Storage::initialize(path.clone()).unwrap();
    assert!(after_failure.theme.is_none());
    store
        .open()
        .unwrap()
        .execute_batch("DROP TRIGGER reject_theme")
        .unwrap();
    let selected = after_failure
        .apply(
            folder.path(),
            SettingsPatch {
                theme: Some("Spotify".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store.save_settings(&selected).unwrap();
    assert!(selected.migrated_theme(9, true).unwrap().is_none());
    let (_, saved, _, _) = Storage::initialize(path).unwrap();
    assert_eq!(saved.theme.as_deref(), Some("Spotify"));
}

#[test]
fn journal_policy_supports_wal_truncate_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let wal_path = dir.path().join("wal.sqlite3");
    let (wal_store, settings, _, _) =
        Storage::initialize_with_policy(wal_path.clone(), JournalPolicy::Wal).unwrap();
    assert_eq!(wal_store.journal_policy(), Some(JournalPolicy::Wal));
    let mode: String = wal_store
        .open()
        .unwrap()
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    wal_store.save_settings(&settings).unwrap();

    let trunc_path = dir.path().join("trunc.sqlite3");
    let (trunc_store, t_settings, _, _) =
        Storage::initialize_with_policy(trunc_path.clone(), JournalPolicy::RollbackTruncate)
            .unwrap();
    assert_eq!(
        trunc_store.journal_policy(),
        Some(JournalPolicy::RollbackTruncate)
    );
    let mode: String = trunc_store
        .with_db(|c| {
            c.pragma_query_value(None, "journal_mode", |r| r.get(0))
                .map_err(AppError::database)
        })
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "truncate");
    let sync_level: i64 = trunc_store
        .with_db(|c| {
            c.pragma_query_value(None, "synchronous", |r| r.get(0))
                .map_err(AppError::database)
        })
        .unwrap();
    assert_eq!(sync_level, 2);
    let updated = t_settings
        .apply(
            dir.path(),
            SettingsPatch {
                default_home: Some(DefaultHome::Explore),
                ..Default::default()
            },
        )
        .unwrap();
    trunc_store.save_settings(&updated).unwrap();

    let copied = dir.path().join("copied.sqlite3");
    trunc_store.checkpoint_and_copy_to(&copied).unwrap();
    let (_, reloaded, _, _) =
        Storage::initialize_with_policy(copied, JournalPolicy::RollbackTruncate).unwrap();
    assert_eq!(reloaded.default_home, DefaultHome::Explore);

    let fallback_db = Connection::open(dir.path().join("fallback.sqlite3")).unwrap();
    let effective = configure_journal_mode(&fallback_db, JournalPolicy::Wal, |_| {
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
            None,
        ))
    })
    .unwrap();
    assert_eq!(effective, JournalPolicy::RollbackTruncate);
    let mode: String = fallback_db
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "truncate");

    let delete_db = Connection::open(dir.path().join("delete_fallback.sqlite3")).unwrap();
    let effective =
        configure_journal_mode(&delete_db, JournalPolicy::Wal, |_| Ok("delete".into())).unwrap();
    assert_eq!(effective, JournalPolicy::RollbackTruncate);
}

#[test]
fn default_home_confirm_exit_and_player_settings_persist_and_repair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("suonelo.sqlite3");
    let (store, fresh, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(fresh.default_home, DefaultHome::Downloads);
    assert!(fresh.confirm_exit_on_pending);
    assert!(!fresh.prefetch_explore);
    assert_eq!(fresh.audio_output_device, None);
    assert!(!fresh.bit_perfect_mode);
    assert!((fresh.player_volume - 0.7).abs() < 1e-6);

    let patched = fresh
        .apply(
            dir.path(),
            SettingsPatch {
                default_home: Some(DefaultHome::Explore),
                confirm_exit_on_pending: Some(false),
                prefetch_explore: Some(true),
                audio_output_device: Some("  USB DAC  ".into()),
                bit_perfect_mode: Some(true),
                player_volume: Some(1.5),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(patched.default_home, DefaultHome::Explore);
    assert!(!patched.confirm_exit_on_pending);
    assert!(patched.prefetch_explore);
    assert_eq!(patched.audio_output_device.as_deref(), Some("USB DAC"));
    assert!(patched.bit_perfect_mode);
    assert_eq!(patched.player_volume, 1.0);
    assert!(
        patched
            .apply(
                dir.path(),
                SettingsPatch {
                    player_volume: Some(f32::NAN),
                    ..Default::default()
                },
            )
            .is_err()
    );
    store.save_settings(&patched).unwrap();
    let (_, reloaded, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(reloaded.default_home, DefaultHome::Explore);
    assert!(!reloaded.confirm_exit_on_pending);
    assert!(reloaded.prefetch_explore);
    assert_eq!(reloaded.audio_output_device.as_deref(), Some("USB DAC"));

    // Legacy v1.0.11 JSON lacking new fields loads defaults without bumping revision.
    store
        .open()
        .unwrap()
        .execute(
            "INSERT INTO settings(id,value) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
            [serde_json::json!({"revision": 5, "quality": 4, "theme": "Suonelo"}).to_string()],
        )
        .unwrap();
    let (_, legacy_loaded, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(legacy_loaded.revision, 5);
    assert_eq!(legacy_loaded.default_home, DefaultHome::Downloads);
    assert!(legacy_loaded.confirm_exit_on_pending);
    assert!(!legacy_loaded.prefetch_explore);
    assert_eq!(legacy_loaded.audio_output_device, None);
    assert!(!legacy_loaded.bit_perfect_mode);
    assert!((legacy_loaded.player_volume - 0.7).abs() < 1e-6);

    // Corrupted defaultHome and prefetchExplore repair to defaults and bump revision once.
    store
        .open()
        .unwrap()
        .execute(
            "INSERT INTO settings(id,value) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value",
            [serde_json::json!({"revision": 5, "defaultHome": "invalid-tab", "prefetchExplore": "yes", "theme": "Suonelo"}).to_string()],
        )
        .unwrap();
    let (_, repaired, _, _) = Storage::initialize(path).unwrap();
    assert_eq!(repaired.default_home, DefaultHome::Downloads);
    assert!(!repaired.prefetch_explore);
    assert_eq!(repaired.revision, 6);
}
