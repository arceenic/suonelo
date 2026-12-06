use super::{entry, opener, rig, wait_for, write_test_flac};
use crate::player::Player;
use crate::player::decoder::PlayerDecoder;
use crate::player::dto::{PlayerEvent, PlayerPlaybackState};
use crate::player::output::AudioFrames;
use decibri_decode::{AudioSpec, FlacWriter};
use std::sync::{Arc, Mutex};
use tauri::ipc::{Channel, InvokeResponseBody};

#[test]
fn compatible_track_markers_present_after_old_samples_without_loss_or_repetition() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.flac");
    write_test_flac(&first, 1);
    let second = directory.path().join("second.flac");
    let samples: Vec<f32> = (0..48_000)
        .flat_map(|n| [0.125 + (n % 64) as f32 / 1024.0, -0.375])
        .collect();
    std::fs::write(
        &second,
        FlacWriter::new(AudioSpec::new(48_000, 2), 24)
            .to_bytes(&samples)
            .unwrap(),
    )
    .unwrap();
    let mut expected = Vec::new();
    for path in [&first, &second] {
        let mut reference = PlayerDecoder::open(path).unwrap();
        while let Some(AudioFrames::I32 { samples, .. }) = reference.next_chunk(480).unwrap() {
            expected.extend_from_slice(samples);
        }
    }
    let (rig, _) = rig(false);
    let player = Player::with_opener(opener(rig.clone()));
    let markers = Arc::new(Mutex::new(Vec::new()));
    let observed = markers.clone();
    let captured = rig.clone();
    let channel = Channel::<PlayerEvent>::new(move |body: InvokeResponseBody| {
        if let InvokeResponseBody::Json(json) = body {
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            if value["kind"] == "snapshot" && value["data"]["track"]["fileId"] == 2 {
                observed
                    .lock()
                    .unwrap()
                    .push(captured.samples.lock().unwrap().len());
            }
        }
        Ok(())
    });
    player.shared.channels.lock().unwrap().push(channel);
    player
        .play_queue(vec![entry(&first, 1), entry(&second, 2)], 0)
        .unwrap();
    wait_for(|| player.snapshot().state == PlayerPlaybackState::Idle);
    assert_eq!(*rig.samples.lock().unwrap(), expected);
    let markers = markers.lock().unwrap();
    assert!(!markers.is_empty());
    assert!(
        markers
            .iter()
            .all(|&accepted_samples| accepted_samples >= 48_000 * 2)
    );
    assert_eq!(
        rig.drops.load(std::sync::atomic::Ordering::Acquire),
        1,
        "compatible pair uses one native session"
    );
}
