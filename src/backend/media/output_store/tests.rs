use super::*;

#[tokio::test]
async fn mp3_preview_receipt_cannot_satisfy_or_replace_full_audio() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let database = root.join("receipts.sqlite3");
    #[cfg(not(target_os = "macos"))]
    crate::storage::Storage::initialize(database.clone()).unwrap();
    #[cfg(target_os = "macos")]
    Connection::open(&database)
        .unwrap()
        .execute_batch(RECEIPT_SCHEMA)
        .unwrap();
    let store = OutputStore::new(database.clone(), root.clone());
    let path = root.join("track - Preview.mp3");
    let cancel = CancellationToken::new();
    let preview = Receipt {
        kind: "audio_preview",
        identity: "42".into(),
        variant: "mp3".into(),
    };
    let full = Receipt {
        kind: "audio",
        ..preview.clone()
    };
    #[cfg(not(target_os = "macos"))]
    let full_path = {
        let full_path = root.join("track.mp3");
        let full_stage = store.stage(&root, ".mp3").await.unwrap();
        fs::write(full_stage.path(), "full audio").unwrap();
        store
            .publish(full_stage, &full_path, &full, &cancel)
            .await
            .unwrap();
        full_path
    };
    let stage = store.stage(&root, ".mp3").await.unwrap();
    fs::write(stage.path(), "preview audio").unwrap();
    store
        .publish(stage, &path, &preview, &cancel)
        .await
        .unwrap();
    assert!(store.verify(&path, &preview, &cancel).await.unwrap());
    assert_eq!(
        store.verify(&path, &full, &cancel).await.unwrap_err().code,
        "output_conflict"
    );
    assert!(store.offer_replacement(&path, "42", &cancel).await.is_err());
    #[cfg(not(target_os = "macos"))]
    assert!(store.verify(&full_path, &full, &cancel).await.unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "preview audio");
    #[cfg(not(target_os = "macos"))]
    {
        let db = Connection::open(&database).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))
                .unwrap(),
            crate::storage::SCHEMA_VERSION
        );
        assert_eq!(
            db.pragma_query_value(None, "integrity_check", |row| row.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        fs::write(&path, "tampered preview").unwrap();
        assert!(store.verify(&path, &preview, &cancel).await.is_err());
    }
}

#[tokio::test]
async fn confirmed_audio_replacement_revalidates_the_path_identity_and_old_digest() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let database = root.join("receipts.sqlite3");
    Connection::open(&database)
        .unwrap()
        .execute_batch(RECEIPT_SCHEMA)
        .unwrap();
    let store = OutputStore::new(database, root.clone());
    let path = root.join("track.flac");
    let cancel = CancellationToken::new();
    let old = Receipt {
        kind: "audio",
        identity: "42".into(),
        variant: "old tags".into(),
    };
    let new = Receipt {
        variant: "new tags".into(),
        ..old.clone()
    };
    let first = store.stage(&root, ".flac").await.unwrap();
    fs::write(first.path(), "old audio").unwrap();
    store.publish(first, &path, &old, &cancel).await.unwrap();
    assert!(store.offer_replacement(&path, "43", &cancel).await.is_err());
    let approval = store.offer_replacement(&path, "42", &cancel).await.unwrap();
    let unapproved = store.stage(&root, ".flac").await.unwrap();
    fs::write(unapproved.path(), "new audio").unwrap();
    assert_eq!(
        store
            .publish(unapproved, &path, &new, &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
    fs::write(&path, "outside edit").unwrap();
    let stale = store.stage(&root, ".flac").await.unwrap();
    fs::write(stale.path(), "new audio").unwrap();
    assert_eq!(
        store
            .publish_replacement(stale, &path, &new, &approval, &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "outside edit");
    fs::write(&path, "old audio").unwrap();
    let approved = store.stage(&root, ".flac").await.unwrap();
    fs::write(approved.path(), "new audio").unwrap();
    assert!(
        !store
            .publish_replacement(approved, &path, &new, &approval, &cancel)
            .await
            .unwrap()
    );
    assert!(store.verify(&path, &new, &cancel).await.unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "new audio");
    assert!(
        store
            .verify_replacement(&path, "42", &approval, &cancel)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn published_file_requires_identity_options_and_digest() {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("receipts.sqlite3");
    Connection::open(&database)
        .unwrap()
        .execute_batch(RECEIPT_SCHEMA)
        .unwrap();
    let store = OutputStore::new(database, root.path().to_owned());
    let root = fs::canonicalize(root.path()).unwrap();
    let stage = store.stage(&root, ".flac").await.unwrap();
    let dest = root.join("track.flac");
    fs::write(stage.path(), "first").unwrap();
    let cancel = CancellationToken::new();
    let mut receipt = Receipt {
        kind: "audio",
        identity: "42".into(),
        variant: "default".into(),
    };
    assert!(
        !store
            .publish(stage, &dest, &receipt, &cancel)
            .await
            .unwrap()
    );
    assert!(store.verify(&dest, &receipt, &cancel).await.unwrap());
    receipt.variant = "different tags".into();
    assert_eq!(
        store
            .verify(&dest, &receipt, &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
    receipt.variant = "default".into();
    fs::write(&dest, "user edit").unwrap();
    assert_eq!(
        store
            .verify(&dest, &receipt, &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
    assert_eq!(fs::read_to_string(&dest).unwrap(), "user edit");
}

#[tokio::test]
async fn interrupted_playlist_replacement_recovers_only_a_known_digest() {
    let root = tempfile::tempdir().unwrap();
    let root_path = fs::canonicalize(root.path()).unwrap();
    let database = root_path.join("receipts.sqlite3");
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch(RECEIPT_SCHEMA).unwrap();
    let store = OutputStore::new(database, root_path.clone());
    let path = root_path.join("saved.m3u");
    let stage = store.stage(&root_path, ".m3u").await.unwrap();
    fs::write(stage.path(), "old export\n").unwrap();
    let cancel = CancellationToken::new();
    let receipt = Receipt {
        kind: "playlist",
        identity: "42".into(),
        variant: "m3u".into(),
    };
    store
        .publish(stage, &path, &receipt, &cancel)
        .await
        .unwrap();
    let old = file_hash(&path, None).unwrap();
    let replacement = root_path.join("next.m3u");
    fs::write(&replacement, "new export\n").unwrap();
    let new = file_hash(&replacement, None).unwrap();
    let key = store.receipt_location(&path);
    let insert = || {
        connection.execute("INSERT INTO media_pending_updates(location, old_sha256, new_sha256) VALUES (?1, ?2, ?3)", params![key, old, new]).unwrap()
    };
    insert();
    assert!(store.verify(&path, &receipt, &cancel).await.unwrap());
    insert();
    fs::write(&path, "new export\n").unwrap();
    assert!(store.verify(&path, &receipt, &cancel).await.unwrap());
    let recorded: String = connection
        .query_row(
            "SELECT sha256 FROM media_receipts WHERE location = ?1",
            [&key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, new);
    connection.execute("INSERT INTO media_pending_updates(location, old_sha256, new_sha256) VALUES (?1, ?2, ?3)", params![key, new, old]).unwrap();
    fs::write(&path, "a user changed the export\n").unwrap();
    assert_eq!(
        store
            .verify(&path, &receipt, &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "a user changed the export\n"
    );
}

type PublishBarrier = (
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);
static PUBLISH_BARRIER: std::sync::Mutex<Option<PublishBarrier>> = std::sync::Mutex::new(None);

fn wait_for_publish_writer(_: i32) -> bool {
    let barrier = PUBLISH_BARRIER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some((entered, release)) = barrier {
        return entered.send(()).is_ok()
            && release
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok();
    }
    true
}

#[tokio::test]
async fn suspend_after_publish_admission_settles_the_atomic_file_and_receipt_once() {
    let directory = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let database = root.join("receipts.sqlite3");
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch(RECEIPT_SCHEMA).unwrap();
    let store = OutputStore::new(database, root.clone());
    let stage = store.stage(&root, ".bin").await.unwrap();
    fs::write(stage.path(), b"complete verified data").unwrap();
    store
        .with_db(|db| {
            db.busy_handler(Some(wait_for_publish_writer))
                .map_err(|_| storage_error())?;
            Ok(())
        })
        .unwrap();
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (entered, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    *PUBLISH_BARRIER.lock().unwrap() = Some((entered, release_rx));
    let lifecycle = crate::lifecycle::Lifecycle::default();
    let tasks = tokio_util::task::TaskTracker::new();
    let stop = CancellationToken::new();
    let (_, cancel) = lifecycle.bind(&stop, &stop, &tasks).unwrap();
    let retired = cancel.clone().drop_guard();
    let target = root.join("published.bin");
    let receipt = Receipt {
        kind: "audio",
        identity: "42".into(),
        variant: "fixture".into(),
    };
    let (publisher, published_path, published_receipt, cancelled) = (
        store.clone(),
        target.clone(),
        receipt.clone(),
        cancel.clone(),
    );
    let publication = tokio::spawn(async move {
        publisher
            .publish(stage, &published_path, &published_receipt, &cancelled)
            .await
    });
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(std::time::Duration::from_secs(3)))
        .await
        .unwrap()
        .unwrap();
    // SQLite writer contention occurs after the final cancel/admission check and
    // file sync, inside the receipt transaction preceding the atomic rename.
    lifecycle.notify(crate::lifecycle::PowerEvent::Suspend);
    while !cancel.is_cancelled() {
        tokio::task::yield_now().await;
    }
    connection.execute_batch("COMMIT").unwrap();
    release.send(()).unwrap();
    assert!(!publication.await.unwrap().unwrap());
    let fresh = CancellationToken::new();
    assert_eq!(fs::read(&target).unwrap(), b"complete verified data");
    assert!(store.verify(&target, &receipt, &fresh).await.unwrap());
    let duplicate = store.stage(&root, ".bin").await.unwrap();
    fs::write(duplicate.path(), b"complete verified data").unwrap();
    assert!(
        store
            .publish(duplicate, &target, &receipt, &fresh)
            .await
            .unwrap()
    );
    let count: i64 = connection
        .query_row("SELECT count(*) FROM media_receipts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    drop(retired);
    tasks.close();
    tasks.wait().await;
}

#[tokio::test]
async fn cleanup_stages_batches_deletions_and_verify_any_variant_checks_receipt_in_single_lookup() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let database = root.join("receipts.sqlite3");
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch(RECEIPT_SCHEMA).unwrap();
    let store = OutputStore::new(database.clone(), root.clone());

    let mut stage_paths = Vec::new();
    for index in 0..5 {
        let stage = store.stage(&root, &format!(".tmp{index}")).await.unwrap();
        fs::write(stage.path(), format!("stage-{index}")).unwrap();
        stage_paths.push(stage.path().to_owned());
        std::mem::forget(stage);
    }
    store.cleanup_stages().await.unwrap();
    for path in stage_paths {
        assert!(!path.exists());
    }
    let remaining_stages: i64 = Connection::open(&database)
        .unwrap()
        .query_row("SELECT count(*) FROM media_stages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining_stages, 0);

    let cover = root.join("cover.jpg");
    let stage = store.stage(&root, ".jpg").await.unwrap();
    fs::write(stage.path(), b"jpg-payload").unwrap();
    let cancel = CancellationToken::new();
    let receipt = Receipt {
        kind: "artwork",
        identity: "alb1".into(),
        variant: "1200".into(),
    };
    store
        .publish(stage, &cover, &receipt, &cancel)
        .await
        .unwrap();

    assert_eq!(
        store
            .verify_any_variant(
                &cover,
                "artwork",
                "alb1",
                &["original", "1200", "600"],
                &cancel
            )
            .await
            .unwrap()
            .as_deref(),
        Some("1200")
    );
    assert_eq!(
        store
            .verify_any_variant(&cover, "artwork", "alb1", &["original"], &cancel)
            .await
            .unwrap_err()
            .code,
        "output_conflict"
    );
}

#[tokio::test]
async fn dangling_symlink_is_rejected_without_discarding_pending_update() {
    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let database = root.join("receipts.sqlite3");
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch(RECEIPT_SCHEMA).unwrap();
    let store = OutputStore::new(database, root.clone());

    let link = root.join("dangling.flac");
    let missing_target = root.join("never-existed.flac");
    #[cfg(unix)]
    let created = std::os::unix::fs::symlink(&missing_target, &link).is_ok();
    #[cfg(windows)]
    let created = std::os::windows::fs::symlink_file(&missing_target, &link).is_ok();
    #[cfg(not(any(unix, windows)))]
    let created = false;
    if !created {
        return;
    }

    let key = store.receipt_location(&link);
    connection
        .execute(
            "INSERT INTO media_pending_updates(location, old_sha256, new_sha256, path_location) VALUES (?1, 'aa', 'bb', ?2)",
            params![key, store.location(&link)],
        )
        .unwrap();

    let cancel = CancellationToken::new();
    let err = store
        .verify_any_variant(&link, "audio", "42", &["flac"], &cancel)
        .await
        .unwrap_err();
    assert_eq!(err.code, "output_conflict");

    // Pending update must remain intact because a dangling symlink is NOT a missing target.
    let pending_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM media_pending_updates WHERE location = ?1",
            [&key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending_count, 1);
}

#[cfg(windows)]
#[tokio::test]
async fn unc_and_dunce_paths_map_to_identical_location_and_receipt_key() {
    let directory = tempfile::tempdir().unwrap();
    let unc_root = fs::canonicalize(directory.path()).unwrap();
    let simplified_root = dunce::canonicalize(directory.path()).unwrap();
    let database = simplified_root.join("receipts.sqlite3");
    Connection::open(&database)
        .unwrap()
        .execute_batch(RECEIPT_SCHEMA)
        .unwrap();

    let store = OutputStore::new(database, unc_root.clone());
    let unc_file = unc_root.join("Track.flac");
    let dunce_file = simplified_root.join("Track.flac");
    assert_eq!(store.location(&unc_file), store.location(&dunce_file));
    assert!(store.location(&unc_file).starts_with("portable:"));
    assert_eq!(
        store.receipt_location(&unc_file),
        store.receipt_location(&dunce_file)
    );

    let safe_unc = safe_directory(&simplified_root, &unc_root.join("Sub"))
        .await
        .unwrap();
    let safe_dunce = safe_directory(&unc_root, &simplified_root.join("Sub"))
        .await
        .unwrap();
    assert_eq!(safe_unc, safe_dunce);
}

#[cfg(unix)]
#[test]
fn non_utf8_unix_paths_encode_without_colliding() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let directory = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(directory.path()).unwrap();
    let p1 = root.join(OsString::from_vec(vec![b't', b'r', b'a', 0xff, b'1']));
    let p2 = root.join(OsString::from_vec(vec![b't', b'r', b'a', 0xfe, b'1']));
    let l1 = paths::encode_location(&root, &p1);
    let l2 = paths::encode_location(&root, &p2);
    assert_ne!(l1, l2);
    assert_eq!(paths::scoped_path(&root, &l1), Some(p1));
    assert_eq!(paths::scoped_path(&root, &l2), Some(p2));
}
