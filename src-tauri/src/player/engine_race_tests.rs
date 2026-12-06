use super::{entry, opener, record_snapshots, rig, wait_for, write_test_flac};
use crate::player::Player;
use crate::player::decoder::PlayerDecoder;
use crate::player::dto::PlayerPlaybackState;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[test]
fn seek_supersedes_output_rebuild_and_retains_latest_selected_endpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("race.flac");
    write_test_flac(&path, 5);
    let (rig, _) = rig(false);
    let base = opener(rig);
    let opens = AtomicUsize::new(0);
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release = Mutex::new(release_rx);
    let devices = Arc::new(Mutex::new(Vec::new()));
    let recorded = devices.clone();
    let player = Arc::new(Player::with_opener(Arc::new(move |request| {
        recorded.lock().unwrap().push(request.device_id.clone());
        if opens.fetch_add(1, Ordering::AcqRel) == 1 {
            entered_tx.send(()).unwrap();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
        }
        base(request)
    })));
    let snapshots = record_snapshots(&player);
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    let target = player.clone();
    let replacement =
        std::thread::spawn(move || target.set_output(None, Some("latest".into()), false));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    snapshots.lock().unwrap().clear();
    let target = player.clone();
    let seek = std::thread::spawn(move || target.seek(2_000).unwrap());
    wait_for(|| player.shared.command_sequence.load(Ordering::Acquire) >= 3);
    release_tx.send(()).unwrap();
    assert_eq!(
        replacement.join().unwrap().unwrap_err().code,
        "player_superseded"
    );
    let sought = seek.join().unwrap();
    assert_eq!(sought.device.as_deref(), Some("latest"));
    assert_eq!(sought.position_ms, 2_000);
    assert_eq!(sought.state, PlayerPlaybackState::Playing);
    assert!(
        snapshots
            .lock()
            .unwrap()
            .iter()
            .filter(|snapshot| snapshot["state"] == "playing")
            .all(|snapshot| snapshot["positionMs"] == 2_000),
        "reopened seek cannot publish Playing0"
    );
    assert_eq!(
        devices.lock().unwrap().as_slice(),
        &[None, Some("latest".into()), Some("latest".into())]
    );
    player.stop().unwrap();
}

#[test]
fn superseded_seek_resolves_both_callers_and_only_latest_prime_restarts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("seeks.flac");
    write_test_flac(&path, 5);
    let (rig, _) = rig(false);
    let player = Arc::new(Player::with_opener(opener(rig.clone())));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    *rig.flush_barrier.lock().unwrap() = Some((entered_tx, release_rx));
    let target = player.clone();
    let older = std::thread::spawn(move || target.seek(1_000));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let target = player.clone();
    let latest = std::thread::spawn(move || target.seek(2_000).unwrap());
    wait_for(|| player.shared.command_sequence.load(Ordering::Acquire) >= 3);
    release_tx.send(()).unwrap();
    let stale = older.join().unwrap();
    let result = latest.join().unwrap();
    assert_eq!(stale.unwrap_err().code, "player_superseded");
    assert!(result.command_id >= 3);
    assert_eq!(result.position_ms, 2_000);
    assert_eq!(result.state, PlayerPlaybackState::Playing);
    player.stop().unwrap();
}

#[test]
fn slow_preparation_keeps_current_decoder_running_and_queue_change_discards_it() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("current.flac");
    write_test_flac(&first, 1);
    let next = directory.path().join("obsolete.flac");
    write_test_flac(&next, 1);
    let (rig, _) = rig(false);
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release = Mutex::new(release_rx);
    let blocked = next.clone();
    let player = Arc::new(Player::with_decoder_opener(
        opener(rig.clone()),
        Arc::new(move |path| {
            if path == blocked {
                entered_tx.send(()).unwrap();
                release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
            PlayerDecoder::open(path)
        }),
    ));
    player
        .play_queue(vec![entry(&first, 1), entry(&next, 2)], 0)
        .unwrap();
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let before = rig.samples.lock().unwrap().len();
    wait_for(|| rig.samples.lock().unwrap().len() >= before + 9_600);
    let replacement = player.play_queue(vec![entry(&first, 3)], 0).unwrap();
    assert_eq!(replacement.track.unwrap().file_id, 3);
    release_tx.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        player.snapshot().track.unwrap().file_id,
        3,
        "late prepared identity must not replace the new queue"
    );
    player.stop().unwrap();
}
