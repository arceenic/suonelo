use super::{MockRig, mock_opener, write_test_flac};
use crate::player::dto::{
    ClockQuality, OutputSessionDto, PlayerPlaybackState, PresentationClockDto, SignalPathMode,
};
use crate::player::output::{OutputRequest, signal_path};
use crate::player::{Player, SinkOpener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

fn entry(id: u64, path: &std::path::Path) -> crate::player::dto::LocalTrackEntry {
    crate::player::dto::LocalTrackEntry {
        job_id: 3,
        file_id: id,
        path: path.to_string_lossy().into_owned(),
        title: "Contract fixture".into(),
        artist: "Fixture".into(),
        album: "Fixture".into(),
        thumbnail: None,
        duration_secs: 5,
        bit_depth: Some(24),
        sample_rate: Some(48_000.0),
        is_preview: false,
    }
}

#[test]
fn session_contract_keeps_requested_source_and_unverified_output_separate() {
    let mut request = OutputRequest {
        device_id: Some("pinned".into()),
        bit_perfect: true,
        sample_rate: 48_000,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
        is_preview: false,
    };
    let path = signal_path(&request, SignalPathMode::BitPerfect, None);
    let session = path.session.unwrap();
    assert_eq!(path.mode, SignalPathMode::ExclusiveUnverified);
    assert_eq!(path.source.unwrap().sample_rate, 48_000);
    assert!(session.accepted_format.is_none());
    assert!(
        session.device_id.is_none(),
        "requested endpoint is not observed endpoint"
    );
    assert!(session.decoder_exact_capable && session.unity_gain);
    request.bits_per_sample = 32;
    let high_precision = signal_path(&request, SignalPathMode::BitPerfect, None)
        .session
        .unwrap();
    assert!(
        !high_precision.decoder_exact_capable,
        "FLAC f32 intermediate cannot preserve >24 valid bits"
    );
    assert!(
        high_precision
            .processing
            .iter()
            .any(|s| s == "decoder_precision_unverified")
    );
}

#[test]
fn negotiated_wire_records_round_trip_and_reject_unknown_contract_tokens() {
    // Recorded qualification data is replayed through the same typed contract as native owners.
    let mut record = serde_json::json!({"id":42,"requestedDevice":"dac","requestedExclusive":true,
        "deviceId":"dac","access":"exclusive","outcome":"exact","formatEvidence":"observed",
        "formatScope":"client_stream","sharedEngineFormat":null,"physicalFormat":null,
        "processing":[],"decoderExactCapable":true,"unityGain":true,
        "acceptedFormat":{"sampleRate":48000,"channels":2,"channelLayout":["front_left","front_right"],
            "layoutEvidence":"inferred","validBits":24,"containerBits":32,
            "representation":"signed_integer","alignment":"msb"}});
    let session: OutputSessionDto = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(serde_json::to_value(session).unwrap(), record);
    record["outcome"] = "converted".into();
    record["acceptedFormat"]["alignment"] = "packed".into();
    assert!(serde_json::from_value::<OutputSessionDto>(record.clone()).is_ok());
    record["acceptedFormat"]["alignment"] = "guess".into();
    assert!(serde_json::from_value::<OutputSessionDto>(record).is_err());
    for quality in ["device", "rendered_minus_queue", "estimated", "unknown"] {
        let clock: PresentationClockDto =
            serde_json::from_value(serde_json::json!({"quality":quality,
            "sourceFrame":100,"sourceSampleRate":48000,"submittedFrames":200,"renderedFrames":150,
            "downstreamQueueFrames":40,"converterDelayFrames":10}))
            .unwrap();
        assert_eq!(serde_json::to_value(clock).unwrap()["quality"], quality);
    }
}

#[test]
fn blocked_load_and_step_keep_generation_and_track_coherent_during_volume() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("track.flac");
    write_test_flac(&file, 5);
    let rig = Arc::new(MockRig::default());
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_rx = Mutex::new(release_rx);
    let base = mock_opener(rig);
    let opener: SinkOpener = Arc::new(move |request| {
        entered_tx.send(()).unwrap();
        release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        base(request)
    });
    let player = Arc::new(Player::with_opener(opener));
    let queue = vec![entry(1, &file), entry(2, &file)];
    let load_player = player.clone();
    let load = std::thread::spawn(move || load_player.play_queue(queue, 0).unwrap());
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let interim = player.set_volume_with_persist(None, 0.23, true).unwrap();
    assert_eq!(interim.track.unwrap().file_id, 1);
    assert_eq!(interim.state, PlayerPlaybackState::Loading);
    release_tx.send(()).unwrap();
    let loaded = load.join().unwrap();
    assert_eq!(
        (loaded.generation, loaded.track),
        (interim.generation, interim.track)
    );
    let step_player = player.clone();
    let step = std::thread::spawn(move || step_player.next().unwrap());
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let interim = player.set_volume_with_persist(None, 0.31, true).unwrap();
    assert_eq!(interim.track.unwrap().file_id, 2);
    assert_eq!(interim.state, PlayerPlaybackState::Loading);
    release_tx.send(()).unwrap();
    let stepped = step.join().unwrap();
    assert_eq!(
        (stepped.generation, stepped.track),
        (interim.generation, interim.track)
    );
    assert!(stepped.generation > loaded.generation && stepped.command_id > loaded.command_id);
    let paused = player.toggle_pause().unwrap();
    assert_eq!(paused.generation, stepped.generation);
    assert!(paused.command_id > stepped.command_id);
    assert_eq!(player.checkpoint().clock.quality, ClockQuality::Unknown);
    let stopped = player.stop().unwrap();
    assert!(stopped.generation > stepped.generation);
    assert!(stopped.track.is_none() && stopped.signal_path.session.is_none());
}

#[test]
fn session_gain_policy_and_callback_switch_atomically_and_saved_gain_survives() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gain.flac");
    write_test_flac(&file, 5);
    let block = Arc::new(AtomicBool::new(false));
    let gains = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release_rx = Arc::new(Mutex::new(release_rx));
    let rig = Arc::new(MockRig::default());
    let opener: SinkOpener = Arc::new({
        let (block, gains) = (block.clone(), gains.clone());
        move |request| {
            let mut out = mock_opener(rig.clone())(request)?;
            let (block, gains, entered_tx, release_rx) = (
                block.clone(),
                gains.clone(),
                entered_tx.clone(),
                release_rx.clone(),
            );
            out.volume_control = Some(Arc::new(move |gain| {
                if block.swap(false, Ordering::SeqCst) {
                    entered_tx.send(()).unwrap();
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
                gains.lock().unwrap().push(gain);
            }));
            Ok(out)
        }
    });
    let player = Arc::new(Player::with_opener(opener));
    player.play_queue(vec![entry(1, &file)], 0).unwrap();
    let exclusive = player.set_output(None, None, true).unwrap();
    assert!(exclusive.signal_path.session.unwrap().unity_gain);
    block.store(true, Ordering::SeqCst);
    let gain_player = player.clone();
    let gain = std::thread::spawn(move || gain_player.set_transient_volume(0.22).unwrap());
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let output_player = player.clone();
    let output = std::thread::spawn(move || output_player.set_output(None, None, false).unwrap());
    release_tx.send(()).unwrap();
    let ack = gain.join().unwrap();
    let shared = output.join().unwrap();
    assert_eq!(ack.effective_gain, 1.0);
    assert_eq!(shared.volume, 0.22);
    assert_eq!(*gains.lock().unwrap().last().unwrap(), 0.22);
    let ack_json = serde_json::to_value(ack).unwrap();
    assert!(ack_json.get("queue").is_none());
    assert!(ack_json.to_string().len() < 200);
    assert!(player.set_transient_volume(f32::NAN).is_err());
}

#[test]
fn exclusive_hardware_volume_adjusts_dac_without_overwriting_shared_volume() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hwvol.flac");
    write_test_flac(&file, 5);
    let hw_writes = Arc::new(Mutex::new(Vec::<f32>::new()));
    let rig = Arc::new(MockRig::default());
    let opener: SinkOpener = Arc::new({
        let hw_writes = hw_writes.clone();
        move |request| {
            let mut out = mock_opener(rig.clone())(request)?;
            if request.bit_perfect {
                if let Some(session) = out.signal_path.session.as_mut() {
                    session.hardware_volume_control = true;
                }
                let hw_writes = hw_writes.clone();
                out.initial_volume = Some(0.42);
                out.volume_control = Some(Arc::new(move |vol| {
                    hw_writes.lock().unwrap().push(vol);
                }));
            }
            Ok(out)
        }
    });
    let player = Player::with_opener(opener);
    player.set_volume_with_persist(None, 0.85, true).unwrap();
    player.play_queue(vec![entry(1, &file)], 0).unwrap();

    // Opening exclusive hardware-volume session reflects initial DAC level without writing 1.0.
    let exclusive = player.set_output(None, None, true).unwrap();
    assert!(exclusive.signal_path.session.as_ref().unwrap().unity_gain);
    assert!(
        exclusive
            .signal_path
            .session
            .as_ref()
            .unwrap()
            .hardware_volume_control
    );
    assert!((exclusive.volume - 0.42).abs() < 1e-6);
    assert!(
        hw_writes.lock().unwrap().is_empty(),
        "opening exclusive hardware volume must never spike or overwrite the DAC level"
    );

    // Adjusting volume during exclusive mode writes directly to the DAC hardware callback.
    let ack = player.set_transient_volume(0.30).unwrap();
    assert!((ack.effective_gain - 0.30).abs() < 1e-6);
    assert_eq!(*hw_writes.lock().unwrap(), vec![0.30]);

    // Switching back to Shared restores the independent Shared software volume (0.85).
    let shared = player.set_output(None, None, false).unwrap();
    assert!((shared.volume - 0.85).abs() < 1e-6);
    assert!(
        !shared
            .signal_path
            .session
            .as_ref()
            .unwrap()
            .hardware_volume_control
    );
}
