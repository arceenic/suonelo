use super::{entry, opener, record_snapshots, rig, wait_for, write_test_flac};
use crate::player::Player;
use crate::player::decoder::PlayerDecoder;
use crate::player::dto::PlayerPlaybackState;
use crate::player::output::AudioFrames;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[test]
fn playing_output_replacement_primes_saved_frame_before_first_content_or_playing_event() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("origin.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(true);
    let player = Arc::new(Player::with_opener(opener(rig.clone())));
    let snapshots = record_snapshots(&player);
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    player.toggle_pause().unwrap();
    player.seek(2_000).unwrap();
    let (written, first_three) = mpsc::sync_channel(1);
    *rig.first.lock().unwrap() = Some(written);
    player.toggle_pause().unwrap();
    first_three.recv_timeout(Duration::from_secs(2)).unwrap();
    rig.samples.lock().unwrap().clear();
    snapshots.lock().unwrap().clear();
    let generation = player.snapshot().generation;
    let (query, queried) = mpsc::sync_channel(1);
    let (release, release_query) = mpsc::sync_channel(1);
    *rig.measurement_barrier.lock().unwrap() = Some((query, release_query));
    let replacing = player.clone();
    let replaced =
        std::thread::spawn(move || replacing.set_output(None, Some("new-endpoint".into()), false));
    queried.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        player.snapshot().generation,
        generation,
        "replacement must await the final native query before advancing generation"
    );
    release.send(()).unwrap();
    let replaced = replaced.join().unwrap().unwrap();
    assert_eq!(
        (replaced.state, replaced.position_ms),
        (PlayerPlaybackState::Playing, 2_000)
    );
    assert_eq!(replaced.clock.source_frame, Some(96_003));
    let mut reference = PlayerDecoder::open(&path).unwrap();
    reference.seek_to_sample(96_003).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer source"),
    };
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(
        &rig.samples.lock().unwrap()[..expected.len()],
        expected,
        "first accepted content must be the saved origin, with no prefix0"
    );
    let snapshots = snapshots.lock().unwrap();
    let playing: Vec<_> = snapshots
        .iter()
        .filter(|snapshot| snapshot["state"] == "playing")
        .collect();
    assert!(!playing.is_empty());
    assert!(
        playing
            .iter()
            .all(|snapshot| snapshot["positionMs"] == 2_000
                && snapshot["clock"]["sourceFrame"] == 96_003)
    );
}

#[test]
fn paused_output_replacement_retains_last_known_frame_when_final_query_is_unknown() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unknown-origin.flac");
    write_test_flac(&path, 1);
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(player.toggle_pause().unwrap().clock.source_frame, Some(3));
    rig.unknown_measurement.store(true, Ordering::Release);
    let replaced = player
        .set_output(None, Some("replacement".into()), false)
        .unwrap();
    assert_eq!(replaced.state, PlayerPlaybackState::Paused);
    assert_eq!(replaced.clock.source_frame, Some(3));
    assert_eq!(player.checkpoint().clock.source_frame, Some(3));
    player.stop().unwrap();
}
