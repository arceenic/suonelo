use super::{entry, opener, record_snapshots, rig, wait_for, write_test_flac};
use crate::player::Player;
use crate::player::decoder::PlayerDecoder;
use crate::player::dto::PlayerPlaybackState;
use crate::player::output::AudioFrames;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[test]
fn paused_seek_primes_exact_target_silently_and_restarts_producer_on_play() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("seek.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(false);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let paused = player.toggle_pause().unwrap();
    assert!(
        paused.clock.source_frame.is_some(),
        "pause captures the content clock before publication"
    );
    rig.samples.lock().unwrap().clear();
    let sought = player.seek(2_000).unwrap();
    assert_eq!(
        (sought.state, sought.position_ms),
        (PlayerPlaybackState::Paused, 2_000)
    );
    std::thread::sleep(Duration::from_millis(30));
    assert!(rig.samples.lock().unwrap().is_empty());
    let mut reference = PlayerDecoder::open(&path).unwrap();
    reference.seek_to_sample(96_000).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer source"),
    };
    player.toggle_pause().unwrap();
    wait_for(|| rig.samples.lock().unwrap().len() > 960 * 2);
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
}

#[test]
fn decoder_seek_failure_is_not_acknowledged_as_target_ready() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("damaged.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(false);
    let player = Player::with_opener(opener(rig));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    player.toggle_pause().unwrap();
    std::fs::write(&path, b"fLaC").unwrap();
    let failed = player.seek(3_000).unwrap();
    assert_eq!(failed.state, PlayerPlaybackState::Error);
    assert_ne!(failed.position_ms, 3_000);
    assert!(failed.error.is_some() && failed.signal_path.session.is_none());
}

#[test]
fn one_device_recovery_attempt_per_incident_and_pinned_failure_preserves_position() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("loss.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(false);
    let base = opener(rig.clone());
    let player = Player::with_opener(std::sync::Arc::new(move |request| {
        if request.device_id.as_deref() == Some("missing") {
            return Err("Selected endpoint is absent.".into());
        }
        base(request)
    }));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    player.seek(1_500).unwrap();
    let paused = player
        .set_output(None, Some("missing".into()), true)
        .unwrap();
    assert_eq!(paused.state, PlayerPlaybackState::Paused);
    assert!(paused.position_ms >= 1_500 && paused.signal_path.session.is_none());
    assert_eq!(
        paused.signal_path.fallback_reason.as_ref(),
        paused.error.as_ref()
    );
    assert!(paused.error.unwrap().contains("Choose an available output"));
    player.set_output(None, None, false).unwrap();
    player.toggle_pause().unwrap();
    rig.fail_writes.store(true, Ordering::Release);
    wait_for(|| {
        player.snapshot().state == PlayerPlaybackState::Paused && player.snapshot().error.is_some()
    });
    let creations = rig.owner_threads.lock().unwrap().len() - rig.drops.load(Ordering::Acquire);
    assert_eq!(
        creations, 3,
        "initial, manual replacement, and one recovery open"
    );
}

#[test]
fn released_pause_reopens_at_exact_sub_millisecond_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("released.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    let snapshots = record_snapshots(&player);
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    rig.fail_pause.store(true, Ordering::Release);
    let paused = player.toggle_pause().unwrap();
    assert_eq!(paused.state, PlayerPlaybackState::Paused);
    assert!(paused.signal_path.session.is_none());
    assert_eq!(paused.clock.source_frame, Some(3));
    assert_eq!(paused.position_ms, 0);
    rig.fail_pause.store(false, Ordering::Release);
    rig.samples.lock().unwrap().clear();
    snapshots.lock().unwrap().clear();
    let mut reference = PlayerDecoder::open(&path).unwrap();
    reference.seek_to_sample(3).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer source"),
    };
    player.toggle_pause().unwrap();
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
    let snapshots = snapshots.lock().unwrap();
    let playing: Vec<_> = snapshots
        .iter()
        .filter(|snapshot| snapshot["state"] == "playing")
        .collect();
    assert!(!playing.is_empty());
    assert!(
        playing
            .iter()
            .all(|snapshot| snapshot["clock"]["sourceFrame"] == 3)
    );
}
