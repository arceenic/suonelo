use super::{entry, opener, rig, wait_for, write_test_flac};
use crate::player::{
    Player,
    decoder::PlayerDecoder,
    dto::{ClockQuality, PlayerPlaybackState},
    output::AudioFrames,
};
use std::{
    sync::{Arc, Mutex, atomic::Ordering, mpsc},
    time::Duration,
};

#[test]
fn sleep_retains_heard_frame_three_after_final_query_fails_and_wake_stays_silent() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sleep.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(player.toggle_pause().unwrap().clock.source_frame, Some(3));
    rig.unknown_measurement.store(true, Ordering::Release);
    let suspended = player.suspend().unwrap();
    assert_eq!(suspended.state, PlayerPlaybackState::Paused);
    assert_eq!(suspended.clock.quality, ClockQuality::Unknown);
    assert!(suspended.signal_path.session.is_none());
    assert_eq!(player.checkpoint().clock.source_frame, Some(3));
    assert_eq!(
        rig.drops.load(Ordering::Acquire),
        1,
        "ACK follows native release"
    );
    assert!(player.toggle_pause().is_err());
    rig.samples.lock().unwrap().clear();
    player.wake();
    std::thread::sleep(Duration::from_millis(25));
    assert!(rig.samples.lock().unwrap().is_empty());
    assert!(player.snapshot().signal_path.session.is_none());
    rig.unknown_measurement.store(false, Ordering::Release);
    let mut reference = PlayerDecoder::open(&path).unwrap();
    reference.seek_to_sample(3).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer fixture"),
    };
    player.toggle_pause().unwrap();
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
}

#[test]
fn sleep_ack_waits_for_superseded_open_to_release_its_native_handle() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("late-open.flac");
    write_test_flac(&path, 1);
    let (rig, _) = rig(false);
    let base = opener(rig.clone());
    let (entered, entered_rx) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    let release_rx = Mutex::new(release_rx);
    let player = Arc::new(Player::with_opener(Arc::new(move |request| {
        entered.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        base(request)
    })));
    let loader = player.clone();
    let load = std::thread::spawn(move || loader.play_queue(vec![entry(&path, 1)], 0));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let sleeper = player.clone();
    let (done, done_rx) = mpsc::sync_channel(1);
    let suspend = std::thread::spawn(move || done.send(sleeper.suspend()).unwrap());
    assert!(done_rx.recv_timeout(Duration::from_millis(40)).is_err());
    release.send(()).unwrap();
    let snapshot = done_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.state, PlayerPlaybackState::Paused);
    assert!(snapshot.signal_path.session.is_none());
    assert_eq!(rig.drops.load(Ordering::Acquire), 1);
    assert_eq!(load.join().unwrap().unwrap_err().code, "player_superseded");
    suspend.join().unwrap();
}

#[test]
fn paused_fractional_millisecond_origin_survives_unknown_query_at_suspend() {
    use decibri_decode::{AudioSpec, FlacWriter};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("44k.flac");
    let samples: Vec<f32> = (0..88_200)
        .map(|index| (index % 200) as f32 / 1_000.0)
        .collect();
    std::fs::write(
        &path,
        FlacWriter::new(AudioSpec::new(44_100, 2), 24)
            .with_level(0)
            .to_bytes(&samples)
            .unwrap(),
    )
    .unwrap();
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    player.toggle_pause().unwrap();
    let sought = player.seek(1).unwrap();
    assert_eq!(sought.position_ms, 0);
    rig.unknown_measurement.store(true, Ordering::Release);
    player.suspend().unwrap();
    assert_eq!(player.checkpoint().clock.source_frame, Some(44));
    assert_eq!(player.snapshot().position_ms, 0);
}

#[test]
fn wake_output_preferences_keep_device_released_until_explicit_play_at_saved_frame() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wake-preferences.flac");
    write_test_flac(&path, 1);
    let (rig, entered) = rig(true);
    let base = opener(rig.clone());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    let player = Player::with_opener(Arc::new(move |request| {
        recorded
            .lock()
            .unwrap()
            .push((request.device_id.clone(), request.bit_perfect));
        base(request)
    }));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let suspended = player.suspend().unwrap();
    assert_eq!(player.checkpoint().clock.source_frame, Some(3));
    assert_eq!(requests.lock().unwrap().len(), 1);
    rig.samples.lock().unwrap().clear();
    player.wake();
    let selected = player
        .set_output(None, Some("wake-choice".into()), true)
        .unwrap();
    assert_eq!(selected.state, PlayerPlaybackState::Paused);
    assert_eq!(selected.track, suspended.track);
    assert_eq!(selected.device.as_deref(), Some("wake-choice"));
    assert!(selected.bit_perfect_requested);
    assert!(selected.signal_path.session.is_none());
    assert_eq!(player.checkpoint().clock.source_frame, Some(3));
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(rig.samples.lock().unwrap().is_empty());
    let playing = player.toggle_pause().unwrap();
    assert_eq!(playing.state, PlayerPlaybackState::Playing);
    assert_eq!(playing.clock.source_frame, Some(3));
    assert_eq!(
        &*requests.lock().unwrap(),
        &[(None, false), (Some("wake-choice".into()), true)]
    );
    let mut reference = PlayerDecoder::open(&path).unwrap();
    reference.seek_to_sample(3).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer fixture"),
    };
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
}
