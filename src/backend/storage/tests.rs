use super::*;
use crate::qobuz::normalize_link;
use crate::{
    locations::SavedLocation,
    media::{LyricsMode, OutputOptions},
    qobuz::BookmarkSummary,
};

#[test]
fn upgrades_the_original_database_without_losing_receipts() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("qbdlx.sqlite3");
    let (storage, _, _, _) = Storage::initialize(path.clone()).unwrap();
    let db = storage.open().unwrap();
    db.execute(
        "INSERT INTO media_receipts VALUES ('portable:track.flac','audio','42','options','digest')",
        [],
    )
    .unwrap();
    db.execute_batch("DROP TABLE media_pending_updates; PRAGMA user_version=1;")
        .unwrap();
    drop(db);
    let (storage, _, _, _) = Storage::initialize(path).unwrap();
    let db = storage.open().unwrap();
    let digest: String = db
        .query_row("SELECT sha256 FROM media_receipts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(digest, "digest");
    let count: i64 = db
        .query_row("SELECT count(*) FROM media_pending_updates", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

#[test]
fn legacy_preferences_pick_up_new_defaults_and_keep_explicit_tags() {
    let settings: Settings = serde_json::from_value(serde_json::json!({
        "revision": 7, "quality": 3, "tags": {"replaygain": true}, "intervalSeconds": 2.0
    }))
    .unwrap();
    assert_eq!(settings.revision, 7);
    assert_eq!(settings.output.quality, 3);
    assert_eq!(settings.output.tags.get("replaygain"), Some(&true));
    assert_eq!(settings.max_connections.limit(), 1);
    assert_eq!(settings.download_mode, DownloadMode::Sequential);
    assert_eq!(settings.output.lyrics_mode, LyricsMode::External);
    assert!(settings.output.download_cover_art);
    assert!(settings.output.allow_fallback);
    assert!(!settings.output.booklet_only);
    let patch: SettingsPatch = serde_json::from_value(serde_json::json!({
        "maxConnections": "unlimited", "intervalSeconds": 10000.0, "coverFilename": "   "
    }))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let updated = settings.apply(directory.path(), patch).unwrap();
    assert_eq!(updated.max_connections.limit(), usize::MAX);
    assert_eq!(updated.interval_seconds, 10000.0);
    assert_eq!(updated.output.cover_filename, "cover");
}

#[test]
fn legacy_flac_preferences_are_ignored_without_losing_other_settings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("qbdlx.sqlite3");
    let (storage, _, _, _) = Storage::initialize(path.clone()).unwrap();
    let mut expected = serde_json::to_value(Settings::default()).unwrap();
    expected["revision"] = serde_json::json!(12);
    expected["quality"] = serde_json::json!(4);
    expected["outputLocation"] = serde_json::json!({ "Portable": "Library" });
    expected["maxConnections"] = serde_json::json!("unlimited");
    expected["theme"] = serde_json::json!("Violet");
    expected["tags"] = serde_json::json!({ "replaygain": true });
    let mut legacy = expected.clone();
    legacy["flacLocation"] = serde_json::json!({ "Portable": "tools/flac.exe" });
    legacy["reencodeFlac"] = serde_json::json!(true);
    storage
        .open()
        .unwrap()
        .execute(
            "INSERT INTO settings (id, value) VALUES (1, ?1)",
            [legacy.to_string()],
        )
        .unwrap();

    let (storage, settings, _, _) = Storage::initialize(path.clone()).unwrap();
    assert_eq!(serde_json::to_value(&settings).unwrap(), expected);
    assert_eq!(
        settings.destination(directory.path()),
        Some(directory.path().join("Library"))
    );
    let dto = serde_json::to_value(settings.dto(directory.path())).unwrap();
    for removed in ["flacLocation", "flacPath", "reencodeFlac"] {
        assert!(dto.get(removed).is_none());
    }

    let patch = serde_json::from_value(serde_json::json!({
        "intervalSeconds": 9.0,
        "flacPath": "missing/flac.exe",
        "reencodeFlac": true,
    }))
    .unwrap();
    let updated = settings.apply(directory.path(), patch).unwrap();
    storage.save_settings(&updated).unwrap();
    expected["intervalSeconds"] = serde_json::json!(9.0);
    expected["revision"] = serde_json::json!(13);
    let (_, reloaded, _, _) = Storage::initialize(path).unwrap();
    assert_eq!(serde_json::to_value(reloaded).unwrap(), expected);
}

#[test]
fn naming_defaults_and_saved_templates_keep_their_spacing() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let database = root.join("qbdlx.sqlite3");
    let (storage, settings, _, _) = Storage::initialize(database.clone()).unwrap();
    assert_eq!(
        settings.output.folder_template,
        "%album artist%/[(%year%)] %album name% [[Q%target quality%]][[%bit depth%-Bit %sampling rate%kHz]]"
    );
    assert_eq!(
        settings.output.filename_template,
        "%track number%. %artist% - %track title%"
    );
    assert!(settings.output.safe_mode);

    // An existing template retains its separator placement on load and unrelated edits.
    let existing_folder = "%album artist%/%album name% [(%year%)]";
    let existing = Settings {
        output: OutputOptions {
            folder_template: existing_folder.into(),
            ..settings.output
        },
        ..settings
    };
    storage.save_settings(&existing).unwrap();
    let (_, loaded, _, _) = Storage::initialize(database.clone()).unwrap();
    let updated = loaded
        .apply(
            root,
            SettingsPatch {
                quality: Some(2),
                safe_mode: Some(false),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    assert_eq!(updated.output.folder_template, existing_folder);

    let folder = "%artist%     %album name%";
    let filename = "%track number%     %track title%";
    let spaced = updated
        .apply(
            root,
            SettingsPatch {
                folder_template: Some(folder.into()),
                filename_template: Some(filename.into()),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    storage.save_settings(&spaced).unwrap();
    let (_, restored, _, _) = Storage::initialize(database).unwrap();
    assert_eq!(restored.output.folder_template, folder);
    assert_eq!(restored.output.filename_template, filename);
    assert!(!restored.output.safe_mode);
    assert_eq!(
        media::preview_output(
            &restored.output.folder_template,
            &restored.output.filename_template,
            2,
            restored.output.safe_mode,
        )
        .unwrap(),
        PathBuf::from("Aster Vale     Music for the Moon").join("03     Quiet orbit.flac")
    );
}

#[test]
fn restores_settings_and_cached_bookmarks_from_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let database = root.join("qbdlx.sqlite3");
    let (storage, settings, _, _) = Storage::initialize(database.clone()).unwrap();
    let next = settings
        .apply(
            root,
            SettingsPatch {
                quality: Some(1),
                interval_seconds: Some(4.0),
                output_path: Some(root.to_string_lossy().into_owned()),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    storage.save_settings(&next).unwrap();
    let mut bookmark = Bookmark::new(
        1,
        normalize_link("https://open.qobuz.com/album/0886443927087").unwrap(),
        "Pending".into(),
    );
    bookmark.update(
        BookmarkSummary {
            activity: None,
            title: "Cached release".into(),
            album_artist: Some("Cached artist".into()),
            album_name: Some("Cached release".into()),
            edition: Some("(Deluxe)".into()),
            bit_depth: Some(24),
            sample_rate: Some(96.0),
            thumbnail_url: None,
            thumbnail: None,
        },
        "account-fingerprint".into(),
    );
    storage.save_bookmarks([&bookmark]).unwrap();

    let (_, settings, bookmarks, next_id) = Storage::initialize(database.clone()).unwrap();
    assert_eq!(settings.output.quality, 1);
    assert_eq!(settings.interval_seconds, 4.0);
    assert!(
        matches!(settings.output_location, Some(SavedLocation::Portable(ref path)) if path.as_os_str().is_empty())
    );
    assert_eq!(bookmarks[&1].dto.title, "Cached release");
    assert_eq!(bookmarks[&1].dto.edition.as_deref(), Some("(Deluxe)"));
    assert_eq!(bookmarks[&1].dto.sampling_rate, Some(96.0));
    assert_eq!(
        bookmarks[&1].fingerprint.as_deref(),
        Some("account-fingerprint")
    );
    assert_eq!(next_id, 2);

    // Legacy bookmark rows without an `edition` JSON field still deserialize cleanly.
    let legacy_key = serde_json::json!({"kind": "album", "id": "legacy01"});
    let legacy = serde_json::json!({
        "key": legacy_key,
        "dto": {
            "id": 2,
            "url": "https://open.qobuz.com/album/legacy01",
            "title": "Legacy release",
            "albumArtist": "Legacy artist",
            "albumName": "Legacy release",
            "bitDepth": 16,
            "samplingRate": 44.1,
            "reason": null,
            "thumbnail": null,
            "resourceKind": "album"
        },
        "fingerprint": "account-fingerprint"
    });
    storage
        .open()
        .unwrap()
        .execute(
            "INSERT INTO bookmarks(id, resource, value) VALUES(2, ?1, ?2)",
            [legacy_key.to_string(), legacy.to_string()],
        )
        .unwrap();
    let (_, _, restored_bookmarks, restored_next_id) = Storage::initialize(database).unwrap();
    assert_eq!(restored_bookmarks[&2].dto.title, "Legacy release");
    assert_eq!(restored_bookmarks[&2].dto.edition, None);
    let serialized_legacy = serde_json::to_value(&restored_bookmarks[&2].dto).unwrap();
    assert!(serialized_legacy.get("edition").is_none());
    let serialized_edition = serde_json::to_value(&restored_bookmarks[&1].dto).unwrap();
    assert_eq!(serialized_edition["edition"], "(Deluxe)");
    assert_eq!(restored_next_id, 3);
}

#[test]
fn wal_applies_performance_pragmas_and_user_version_gates_ddl_and_artwork_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let wal_path = dir.path().join("wal-fast.sqlite3");
    let wal_startup =
        Storage::initialize_with_startup_state(wal_path.clone(), JournalPolicy::Wal).unwrap();
    assert!(!wal_startup.has_pending_stages);
    wal_startup
        .storage
        .with_db(|db| {
            let temp_store: i64 = db
                .pragma_query_value(None, "temp_store", |r| r.get(0))
                .unwrap();
            let cache_size: i64 = db
                .pragma_query_value(None, "cache_size", |r| r.get(0))
                .unwrap();
            let mmap_size: i64 = db
                .pragma_query_value(None, "mmap_size", |r| r.get(0))
                .unwrap();
            assert_eq!(temp_store, 2);
            assert_eq!(cache_size, -16000);
            assert_eq!(mmap_size, 67_108_864);
            // Dropping an artwork index without lowering user_version demonstrates that
            // reopening at SCHEMA_VERSION skips DDL & ensure_artwork_indexes.
            db.execute("DROP INDEX idx_explore_artwork_pins_source", [])
                .unwrap();
            Ok(())
        })
        .unwrap();
    drop(wal_startup);

    let reopened =
        Storage::initialize_with_startup_state(wal_path.clone(), JournalPolicy::Wal).unwrap();
    assert!(!reopened.has_pending_stages);
    reopened
        .storage
        .with_db(|db| {
            let still_missing: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_explore_artwork_pins_source'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(still_missing, 0);
            db.pragma_update(None, "user_version", SCHEMA_VERSION - 1)
                .unwrap();
            Ok(())
        })
        .unwrap();
    drop(reopened);

    let (migrated, ..) = Storage::initialize_with_policy(wal_path, JournalPolicy::Wal).unwrap();
    migrated
        .with_db(|db| {
            let restored: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_explore_artwork_pins_source'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(restored, 1);
            Ok(())
        })
        .unwrap();

    let trunc_path = dir.path().join("trunc-fast.sqlite3");
    let (trunc_store, ..) =
        Storage::initialize_with_policy(trunc_path, JournalPolicy::RollbackTruncate).unwrap();
    trunc_store
        .with_db(|db| {
            let cache_size: i64 = db
                .pragma_query_value(None, "cache_size", |r| r.get(0))
                .unwrap();
            assert_ne!(cache_size, -16000);
            Ok(())
        })
        .unwrap();
}

#[test]
fn changing_pinned_audio_device_clears_stale_name_and_transport() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let settings = Settings::default();
    let pinned_bt = settings
        .apply(
            root,
            SettingsPatch {
                audio_output_device: Some("airpods-uid".into()),
                audio_output_device_name: Some("AirPods Pro".into()),
                audio_output_device_transport: Some(
                    crate::player::dto::AudioTransportKind::Bluetooth,
                ),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    assert_eq!(
        pinned_bt.audio_output_device.as_deref(),
        Some("airpods-uid")
    );
    assert_eq!(
        pinned_bt.audio_output_device_name.as_deref(),
        Some("AirPods Pro")
    );
    assert_eq!(
        pinned_bt.audio_output_device_transport,
        Some(crate::player::dto::AudioTransportKind::Bluetooth)
    );

    // Switching to another device ID without supplying a name/transport must clear stale values.
    let switched = pinned_bt
        .apply(
            root,
            SettingsPatch {
                audio_output_device: Some("dac-uid".into()),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    assert_eq!(switched.audio_output_device.as_deref(), Some("dac-uid"));
    assert!(switched.audio_output_device_name.is_none());
    assert!(switched.audio_output_device_transport.is_none());

    // Clearing device ID clears both name and transport.
    let cleared = pinned_bt
        .apply(
            root,
            SettingsPatch {
                audio_output_device: Some(String::new()),
                ..SettingsPatch::default()
            },
        )
        .unwrap();
    assert!(cleared.audio_output_device.is_none());
    assert!(cleared.audio_output_device_name.is_none());
    assert!(cleared.audio_output_device_transport.is_none());
}

#[path = "theme_tests.rs"]
mod suonelo_theme_tests;
