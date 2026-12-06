use super::{entry, opener, record_snapshots, rig, wait_for, write_test_flac};
use crate::player::Player;
use crate::player::decoder::PlayerDecoder;
use crate::player::dto::PlayerPlaybackState;
use crate::player::output::AudioFrames;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn unspecified_flac_total_keeps_clock_seeks_and_exact_output_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unspecified.flac");
    write_test_flac(&path, 5);
    let mut encoded = std::fs::read(&path).unwrap();
    assert_eq!(&encoded[..4], b"fLaC");
    assert_eq!(encoded[4] & 0x7f, 0, "STREAMINFO is first");
    // STREAMINFO total samples occupies the low36bits of its rate/channel/depth
    // word. Zero means unspecified; encoded frames and original MD5 stay intact.
    encoded[8 + 13] &= 0xf0;
    encoded[8 + 14..8 + 18].fill(0);
    std::fs::write(&path, encoded).unwrap();
    let mut reference = PlayerDecoder::open(&path).unwrap();
    assert_eq!(reference.exact_total_samples(), None);
    assert_eq!(reference.total_samples(), 0);
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    let snapshots = record_snapshots(&player);
    let mut track = entry(&path, 1);
    track.duration_secs = 1; // deliberately short display estimate, not a source bound
    player.play_queue(vec![track], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    player.toggle_pause().unwrap();
    player.toggle_pause().unwrap();
    wait_for(|| player.snapshot().position_ms > 1_000);
    let playing = player.seek(1_500).unwrap();
    assert_eq!(
        (playing.state, playing.position_ms),
        (PlayerPlaybackState::Playing, 1_500)
    );
    player.toggle_pause().unwrap();
    let paused = player.seek(2_000).unwrap();
    assert_eq!(
        (paused.state, paused.position_ms),
        (PlayerPlaybackState::Paused, 2_000)
    );
    rig.samples.lock().unwrap().clear();
    let (written, captured) = mpsc::sync_channel(1);
    *rig.first.lock().unwrap() = Some(written);
    player.toggle_pause().unwrap();
    captured.recv_timeout(Duration::from_secs(2)).unwrap();
    let checkpoint = player.toggle_pause().unwrap();
    assert_eq!(checkpoint.clock.source_frame, Some(96_003));
    assert_eq!(checkpoint.position_ms, 2_000);
    rig.samples.lock().unwrap().clear();
    snapshots.lock().unwrap().clear();
    let replaced = player
        .set_output(None, Some("other".into()), false)
        .unwrap();
    assert_eq!(replaced.state, PlayerPlaybackState::Paused);
    assert_eq!(
        replaced.position_ms, 2_000,
        "display estimate cannot rewind exact heard position"
    );
    std::thread::sleep(Duration::from_millis(20));
    assert!(rig.samples.lock().unwrap().is_empty());
    assert!(
        snapshots
            .lock()
            .unwrap()
            .iter()
            .all(|snapshot| snapshot["state"] != "playing"),
        "paused output replacement must never publish transient Playing"
    );
    reference.seek_to_sample(96_003).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer source"),
    };
    player.toggle_pause().unwrap();
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
}
