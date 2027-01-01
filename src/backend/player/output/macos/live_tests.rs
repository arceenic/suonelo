//! Live macOS Core Audio HAL hardware tests (opt-in via `-- --ignored --nocapture`).

use crate::player::dto::{OutputAccess, SessionOutcome, SignalPathMode};
use crate::player::output::{AudioFrames, OutputRequest};
use objc2_core_audio as ca;
use std::sync::atomic::{AtomicBool, AtomicU32};

#[test]
#[ignore = "requires live macOS Core Audio hardware access outside sandbox"]
fn macos_live_dac_exclusive_rate_switch_and_volume_control() {
    let devices = super::list_audio_devices().expect("list macOS audio devices");
    assert!(
        !devices.is_empty(),
        "expected at least one macOS output device"
    );
    let dev = super::device::resolve_device(None, true).expect("resolve default exclusive DAC");
    let streams = super::lease::output_streams(dev.id).expect("output streams");
    let stream_id = streams[0];

    // Snapshot baseline state to verify exact restoration afterward.
    let baseline_rate = super::lease::nominal_sample_rate(dev.id).expect("baseline rate");
    let baseline_phys =
        super::lease::stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)
            .expect("baseline physical format");
    let baseline_vol = super::volume::effective_hardware_volume(dev.id, dev.output_channels);
    let baseline_mute = super::volume::get_hardware_mute(dev.id, dev.output_channels);

    // Discover supported rates (e.g. 44.1 / 48 / 88.2 / 96 kHz) on this host DAC.
    let mut test_rates: Vec<u32> = [44_100_u32, 48_000, 88_200, 96_000]
        .into_iter()
        .filter(|&rate| {
            super::get_prop_vec::<ca::AudioStreamRangedDescription>(
                stream_id,
                super::addr(
                    ca::kAudioStreamPropertyAvailablePhysicalFormats,
                    super::GLOBAL,
                ),
            )
            .unwrap_or_default()
            .iter()
            .any(|d| {
                let r = f64::from(rate);
                (d.mSampleRateRange.mMinimum <= r + 0.5 && d.mSampleRateRange.mMaximum >= r - 0.5)
                    || (d.mFormat.mSampleRate - r).abs() < 0.5
            })
        })
        .collect();
    if test_rates.is_empty() {
        test_rates.push(baseline_rate.round() as u32);
    }

    for rate in test_rates {
        let req = OutputRequest {
            device_id: Some(dev.uid.clone()),
            bit_perfect: true,
            sample_rate: rate,
            channels: 2,
            bits_per_sample: 24,
            is_lossless: true,
            is_preview: false,
        };
        let mut opened = super::open_output(&req)
            .unwrap_or_else(|e| panic!("open exclusive at {rate} Hz failed: {e}"));

        // Verify macOS Audio MIDI Setup nominal sample rate and hog mode ownership.
        let actual_rate = super::lease::nominal_sample_rate(dev.id).expect("readback rate");
        assert!(
            (actual_rate - f64::from(rate)).abs() < 0.5,
            "Audio MIDI Setup nominal rate mismatch: expected {rate}, got {actual_rate}"
        );
        let owner = super::device::hog_pid(dev.id).expect("readback hog");
        assert_eq!(owner, std::process::id() as libc::pid_t);

        // Verify device enumeration still reports the hogged default output as default + exclusive.
        let live_devices = super::list_audio_devices().expect("list devices during exclusive hog");
        let hogged_dto = live_devices
            .iter()
            .find(|d| d.id == dev.uid)
            .expect("hogged default device present in device list");
        assert!(
            hogged_dto.is_default,
            "hogged default output must remain is_default=true while Core Audio reports default=0"
        );
        assert!(
            hogged_dto.supports_exclusive,
            "hogged default output must remain supports_exclusive=true"
        );

        // Verify Suonelo PCM metadata & bit-perfect path.
        assert_eq!(opened.signal_path.mode, SignalPathMode::BitPerfect);
        let session = opened.signal_path.session.as_ref().expect("session");
        assert_eq!(session.access, OutputAccess::Exclusive);
        assert_eq!(session.outcome, SessionOutcome::Exact);
        assert!(session.unity_gain);
        assert!(session.processing.is_empty());
        assert_eq!(
            session
                .accepted_format
                .as_ref()
                .expect("accepted")
                .sample_rate,
            rate
        );
        assert_eq!(
            session
                .physical_format
                .as_ref()
                .expect("physical")
                .sample_rate,
            rate
        );

        // Verify live hardware DAC volume adjustment when supported by host DAC.
        if session.hardware_volume_control {
            let apply = opened
                .volume_control
                .as_ref()
                .expect("hardware volume control callback");
            let current = opened.initial_volume.unwrap_or(0.25);
            let target = if current > 0.2 {
                (current - 0.05).max(0.05)
            } else {
                (current + 0.05).min(0.35)
            };
            apply(target);
            let observed = super::volume::get_readable_output_volume(dev.id, dev.output_channels)
                .expect("readable hardware volume");
            assert!(
                (observed - target).abs() < 0.05,
                "hardware DAC volume did not update: target={target}, observed={observed}"
            );
            // Restore original DAC volume immediately.
            if let Some(orig) = baseline_vol {
                apply(orig);
            }
            if let Some(muted) = baseline_mute {
                let _ = super::volume::set_hardware_mute(dev.id, dev.output_channels, muted);
            }
        }

        // Write a short silent burst through direct HAL IOProc and cleanly drain & close.
        let silent = vec![0_i32; 2048 * 2];
        let cancel = AtomicBool::new(false);
        let gain = AtomicU32::new(1.0_f32.to_bits());
        let written = opened
            .sink
            .write(
                AudioFrames::I32 {
                    samples: &silent,
                    bits_per_sample: 24,
                },
                &gain,
                &cancel,
            )
            .expect("write silent burst");
        assert!(written > 0);
        opened.sink.drain(&cancel).expect("drain HAL sink");
        opened.sink.close().expect("close HAL sink");

        // Verify hog released & baseline format/rate restored immediately after close!
        assert_eq!(super::device::hog_pid(dev.id).expect("post-close hog"), -1);
        let restored_rate = super::lease::nominal_sample_rate(dev.id).expect("restored rate");
        assert!(
            (restored_rate - baseline_rate).abs() < 0.5,
            "baseline rate not restored: expected {baseline_rate}, got {restored_rate}"
        );
        let restored_phys =
            super::lease::stream_asbd(stream_id, ca::kAudioStreamPropertyPhysicalFormat)
                .expect("restored physical format");
        assert!(super::format::asbd_matches(&restored_phys, &baseline_phys));
    }

    // Unsupported rate is refused by exclusive open and falls back cleanly to shared mode.
    let bad_rate_req = OutputRequest {
        device_id: Some(dev.uid.clone()),
        bit_perfect: true,
        sample_rate: 768_000,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
        is_preview: false,
    };
    assert!(super::open_exclusive(&bad_rate_req).is_err());
    let mut fallback =
        super::open_output(&bad_rate_req).expect("open_output should fall back to shared");
    assert_eq!(fallback.signal_path.mode, SignalPathMode::FallbackShared);
    assert!(fallback.signal_path.fallback_reason.is_some());
    assert_eq!(
        fallback
            .signal_path
            .session
            .as_ref()
            .expect("session")
            .access,
        OutputAccess::Shared
    );
    fallback.sink.close().expect("close fallback shared sink");

    // Shared mode MUST open cleanly with observed accepted, shared_engine, and physical formats.
    let shared_req = OutputRequest {
        device_id: Some(dev.uid),
        bit_perfect: false,
        sample_rate: 44_100,
        channels: 2,
        bits_per_sample: 16,
        is_lossless: true,
        is_preview: false,
    };
    let mut shared = super::open_output(&shared_req).expect("open shared mode");
    let shared_session = shared.signal_path.session.as_ref().expect("shared session");
    assert_eq!(shared_session.access, OutputAccess::Shared);
    assert!(shared_session.accepted_format.is_some());
    assert!(shared_session.shared_engine_format.is_some());
    assert!(shared_session.physical_format.is_some());
    assert!(!shared_session.hardware_volume_control);
    shared.sink.close().expect("close shared sink");
}

#[test]
#[ignore = "requires live macOS Core Audio hardware access outside sandbox"]
fn macos_live_player_end_to_end_exclusive_midi_setup_sync_and_volume() {
    use crate::player::Player;
    use crate::player::dto::{LocalTrackEntry, PlayerPlaybackState};
    use std::time::{Duration, Instant};

    let dev = super::device::resolve_device(None, true).expect("default exclusive DAC");
    let baseline_rate = super::lease::nominal_sample_rate(dev.id).expect("baseline rate");
    let baseline_vol = super::volume::effective_hardware_volume(dev.id, dev.output_channels);
    let baseline_mute = super::volume::get_hardware_mute(dev.id, dev.output_channels);

    let tmp = tempfile::tempdir().expect("tempdir for e2e fixtures");
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("scripts/tests/make-audio-fixtures.py");
    let status = std::process::Command::new("python3")
        .arg(&script)
        .arg("--out")
        .arg(tmp.path())
        .arg("--duration")
        .arg("0.6")
        .arg("--long-duration")
        .arg("0.6")
        .arg("--no-verify-roundtrip")
        .status()
        .expect("generate e2e fixtures");
    assert!(status.success(), "fixture generation failed");

    let mk_track = |id: u64, fname: &str, bits: Option<u32>, rate: f64| LocalTrackEntry {
        job_id: 1,
        file_id: id,
        path: tmp.path().join(fname).to_string_lossy().into_owned(),
        title: fname.into(),
        artist: "Fixture".into(),
        album: "E2E".into(),
        thumbnail: None,
        duration_secs: 1,
        bit_depth: bits,
        sample_rate: Some(rate),
        is_preview: false,
    };

    let player = Player::new();
    player
        .set_volume_with_persist(None, 0.65, true)
        .expect("set shared baseline volume");
    player
        .set_output(None, Some(dev.uid.clone()), true)
        .expect("enable exclusive output");

    // 1. Play 48 kHz 24-bit FLAC in Exclusive mode -> Audio MIDI Setup & snapshot must reflect 48 kHz.
    let queue = vec![
        mk_track(1, "flac_24bit_48000hz_2ch.flac", Some(24), 48_000.0),
        mk_track(2, "wav_16bit_44100hz_2ch.wav", Some(16), 44_100.0),
        mk_track(3, "alac_24bit_48000hz_2ch.m4a", Some(24), 48_000.0),
    ];
    let snap48 = player.play_queue(queue, 0).expect("play 48kHz FLAC");
    assert_eq!(snap48.state, PlayerPlaybackState::Playing);
    assert_eq!(snap48.signal_path.mode, SignalPathMode::BitPerfect);
    assert_eq!(snap48.signal_path.sample_rate, Some(48_000));
    assert_eq!(snap48.signal_path.bit_depth, Some(24));
    let sess48 = snap48.signal_path.session.as_ref().expect("48kHz session");
    assert_eq!(sess48.access, OutputAccess::Exclusive);
    assert_eq!(sess48.outcome, SessionOutcome::Exact);
    assert!(sess48.unity_gain);
    assert_eq!(
        sess48
            .accepted_format
            .as_ref()
            .expect("accepted")
            .sample_rate,
        48_000
    );
    assert_eq!(
        sess48
            .physical_format
            .as_ref()
            .expect("physical")
            .sample_rate,
        48_000
    );
    let midi_rate_48 = super::lease::nominal_sample_rate(dev.id).expect("MIDI rate 48k");
    assert!((midi_rate_48 - 48_000.0).abs() < 0.5, "got {midi_rate_48}");

    // 2. Adjust volume live during Exclusive playback via Player API.
    if sess48.hardware_volume_control {
        let target = if snap48.volume > 0.2 {
            (snap48.volume - 0.05).max(0.05)
        } else {
            (snap48.volume + 0.05).min(0.35)
        };
        let ack = player
            .set_transient_volume(target)
            .expect("live exclusive volume");
        assert!((ack.effective_gain - target).abs() < 1e-4);
        let observed = super::volume::get_readable_output_volume(dev.id, dev.output_channels)
            .expect("DAC volume after live change");
        assert!((observed - target).abs() < 0.05);
        if let Some(orig) = baseline_vol {
            let _ = player.set_transient_volume(orig);
        }
        if let Some(muted) = baseline_mute {
            let _ = super::volume::set_hardware_mute(dev.id, dev.output_channels, muted);
        }
    }

    // 3. Step to 44.1 kHz 16-bit WAV -> Audio MIDI Setup & snapshot must switch to 44.1 kHz.
    let snap44 = player.next().expect("step to 44.1kHz WAV");
    assert_eq!(snap44.signal_path.mode, SignalPathMode::BitPerfect);
    assert_eq!(snap44.signal_path.sample_rate, Some(44_100));
    assert_eq!(snap44.signal_path.bit_depth, Some(16));
    let midi_rate_44 = super::lease::nominal_sample_rate(dev.id).expect("MIDI rate 44.1k");
    assert!((midi_rate_44 - 44_100.0).abs() < 0.5, "got {midi_rate_44}");

    // 4. Step to 48 kHz 24-bit ALAC (.m4a) -> Audio MIDI Setup switches back to 48 kHz.
    let snap_alac = player.next().expect("step to 48kHz ALAC");
    assert_eq!(snap_alac.signal_path.mode, SignalPathMode::BitPerfect);
    assert_eq!(snap_alac.signal_path.sample_rate, Some(48_000));
    let midi_rate_alac = super::lease::nominal_sample_rate(dev.id).expect("MIDI rate ALAC");
    assert!(
        (midi_rate_alac - 48_000.0).abs() < 0.5,
        "got {midi_rate_alac}"
    );

    // 5. Switch to Shared mode -> independent Shared volume (0.65) restored & hog released.
    let snap_shared = player
        .set_output(None, Some(dev.uid.clone()), false)
        .expect("switch to shared");
    assert_eq!(snap_shared.signal_path.mode, SignalPathMode::Shared);
    assert!((snap_shared.volume - 0.65).abs() < 1e-4);
    assert_eq!(super::device::hog_pid(dev.id).expect("shared hog pid"), -1);

    // Let playback advance briefly, then stop and verify baseline restoration.
    let wait_until = Instant::now() + Duration::from_millis(150);
    while Instant::now() < wait_until {
        std::thread::sleep(Duration::from_millis(15));
    }
    player.stop().expect("stop player");
    assert_eq!(super::device::hog_pid(dev.id).expect("final hog pid"), -1);
    let restored = super::lease::nominal_sample_rate(dev.id).expect("restored MIDI rate");
    assert!(
        (restored - baseline_rate).abs() < 0.5,
        "baseline rate not restored: expected {baseline_rate}, got {restored}"
    );
}
