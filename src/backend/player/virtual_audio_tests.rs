//! Automated end-to-end tests exercising Bluetooth codecs, fallback, grace window,
//! HFP cooldown recovery, and reconnect flows via the ephemeral `VirtualAudioBus`.

use super::Player;
use super::dto::{
    AudioTransportKind, BluetoothCodec, LocalTrackEntry, OutputAccess, PlayerPlaybackState,
    SessionOutcome, SignalPathMode,
};
use super::output::backend::{NativeOutputBackend, OutputBackend};
use super::virtual_audio::{MAX_AUDIBLE_TEST_GAIN, VirtualAudioBus, VirtualDeviceSpec};
use crate::app::App;
use crate::storage::SettingsPatch;
use decibri_decode::{AudioSpec, FlacWriter};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_millis(160);
const COOLDOWN: Duration = Duration::from_millis(180);

fn write_flac(path: &Path, rate: u32, bits: u8, secs: f32) -> Vec<i32> {
    let frames = (rate as f32 * secs) as usize;
    let scale = (1_u32 << (bits - 1)) as f32;
    let peak = if bits <= 16 { 4_000.0 } else { 1_000_000.0 };
    let mut samples_i32 = Vec::with_capacity(frames * 2);
    let mut samples_f32 = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let phase = 2.0 * std::f32::consts::PI * 440.0 * (i as f32 / rate as f32);
        let v = (phase.sin() * peak).round() as i32;
        samples_i32.push(v);
        samples_i32.push(-v);
        samples_f32.push(v as f32 / scale);
        samples_f32.push(-v as f32 / scale);
    }
    let bytes = FlacWriter::new(
        AudioSpec {
            sample_rate: rate,
            channels: 2,
        },
        bits,
    )
    .to_bytes(&samples_f32)
    .unwrap();
    std::fs::write(path, bytes).unwrap();
    samples_i32
}

fn track(id: u64, path: &Path, rate: u32, bits: u32) -> LocalTrackEntry {
    LocalTrackEntry {
        job_id: 1,
        file_id: id,
        path: path.to_string_lossy().into_owned(),
        title: format!("Virtual track {id}"),
        artist: "Test Artist".into(),
        album: "Test Album".into(),
        thumbnail: None,
        duration_secs: 2,
        bit_depth: Some(bits),
        sample_rate: Some(f64::from(rate)),
        is_preview: false,
    }
}

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

fn notices(events: &Arc<Mutex<Vec<serde_json::Value>>>) -> Vec<serde_json::Value> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.get("kind").and_then(|k| k.as_str()) == Some("notice"))
        .map(|e| e["data"].clone())
        .collect()
}

fn notices_of_kind(
    events: &Arc<Mutex<Vec<serde_json::Value>>>,
    kind: &str,
) -> Vec<serde_json::Value> {
    notices(events)
        .into_iter()
        .filter(|n| n.get("kind").and_then(|k| k.as_str()) == Some(kind))
        .collect()
}

#[test]
fn lossy_bt_sbc_and_aac_auto_fallback_and_preserve_pref() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("t1.flac");
    let f2 = dir.path().join("t2.flac");
    write_flac(&f1, 44_100, 16, 1.0);
    write_flac(&f2, 44_100, 16, 1.0);

    for bt in [
        VirtualDeviceSpec::lossy_bt_aac(true),
        VirtualDeviceSpec::lossy_bt_sbc(true),
    ] {
        let bt_id = bt.id.clone();
        let bus = VirtualAudioBus::new(vec![bt]);
        let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
        let events = player.subscribe_raw_events();
        player.set_output(None, Some(bt_id), true).unwrap();

        let snap = player
            .play_queue(
                vec![track(1, &f1, 44_100, 16), track(2, &f2, 44_100, 16)],
                0,
            )
            .unwrap();
        assert_eq!(snap.signal_path.mode, SignalPathMode::FallbackShared);
        assert!(snap.bit_perfect_requested);
        assert_eq!(bus.exclusive_attempts(), 0);
        assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);

        // Next track, seek, and pause/resume emit zero duplicate notices.
        player.next().unwrap();
        player.seek(100).unwrap();
        player.toggle_pause().unwrap();
        player.toggle_pause().unwrap();
        assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);
    }
}

#[test]
fn lossless_bt_aptx_lossless_16_44_exact_and_24_96_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let f16 = dir.path().join("16_44.flac");
    let f24 = dir.path().join("24_96.flac");
    let expected_pcm = write_flac(&f16, 44_100, 16, 0.25);
    write_flac(&f24, 96_000, 24, 2.0);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossless_bt_aptx(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player
        .set_output(None, Some("vbt-lossless-aptx".into()), true)
        .unwrap();

    let s16 = player
        .play_queue(
            vec![track(1, &f16, 44_100, 16), track(2, &f24, 96_000, 24)],
            0,
        )
        .unwrap();
    assert_eq!(s16.signal_path.mode, SignalPathMode::BitPerfect);
    let sess = s16.signal_path.session.as_ref().unwrap();
    assert_eq!(sess.access, OutputAccess::Exclusive);
    assert_eq!(sess.outcome, SessionOutcome::Exact);
    assert!(sess.unity_gain);
    assert!(notices(&events).is_empty());

    // Let track 0 drain completely and auto-advance to track 1 rather than racing
    // `player.next()` against natural end-of-track transition.
    assert!(wait_until(Duration::from_secs(3), || {
        let s = player.snapshot();
        s.index == 1 && s.state == PlayerPlaybackState::Playing
    }));
    let cap0 = bus.snapshot_captures()[0].clone();
    assert_eq!(cap0.access, OutputAccess::Exclusive);
    assert_eq!(cap0.mode, SignalPathMode::BitPerfect);
    assert_eq!(cap0.sample_rate, 44_100);
    assert_eq!(cap0.valid_bits, 16);
    assert!(cap0.unity_gain);
    assert!(
        cap0.pcm_i32_samples.len() >= expected_pcm.len(),
        "captured {} samples, expected at least {}",
        cap0.pcm_i32_samples.len(),
        expected_pcm.len()
    );
    assert_eq!(
        &cap0.pcm_i32_samples[..expected_pcm.len()],
        expected_pcm.as_slice()
    );

    let s24 = player.snapshot();
    assert_eq!(s24.signal_path.mode, SignalPathMode::FallbackShared);
    assert!(!s24.signal_path.session.as_ref().unwrap().unity_gain);
    assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);

    // Unrelated TopologyChanged event must NOT spuriously reopen ceiling-fallback session.
    let count_before = bus.snapshot_captures().len();
    bus.add_device(VirtualDeviceSpec::lossy_bt_sbc(false));
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(player.snapshot().state, PlayerPlaybackState::Playing);
    assert_eq!(bus.snapshot_captures().len(), count_before);
}

#[test]
fn classic_lossy_aptx_stays_shared_only() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 0.5);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::classic_bt_aptx(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player
        .set_output(None, Some("vbt-classic-aptx".into()), true)
        .unwrap();
    let snap = player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    assert_eq!(snap.signal_path.mode, SignalPathMode::FallbackShared);
    assert_eq!(bus.exclusive_attempts(), 0);
}

#[test]
fn mid_stream_codec_downgrade_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossless_bt_aptx(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player
        .set_output(None, Some("vbt-lossless-aptx".into()), true)
        .unwrap();
    let initial = player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    assert_eq!(initial.signal_path.mode, SignalPathMode::BitPerfect);

    bus.set_codec("vbt-lossless-aptx", BluetoothCodec::Aac);
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().signal_path.mode == SignalPathMode::FallbackShared
    }));
    assert!(player.snapshot().bit_perfect_requested);
    assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);
    assert!(events.lock().unwrap().iter().any(|e| {
        e.get("kind").and_then(|k| k.as_str()) == Some("devicesChanged")
            && e["data"][0]["supportsExclusive"] == serde_json::json!(false)
    }));

    bus.set_codec("vbt-lossless-aptx", BluetoothCodec::AptxLossless);
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().signal_path.mode == SignalPathMode::BitPerfect
    }));
}

#[test]
fn pinned_companion_app_renegotiation_within_grace_avoids_speaker_bounce() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(true),
        VirtualDeviceSpec::lossless_bt_aptx(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player
        .set_output(None, Some("vbt-lossless-aptx".into()), true)
        .unwrap();
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();

    // Drop and return as AAC inside grace window.
    bus.remove_device("vbt-lossless-aptx");
    assert!(wait_until(Duration::from_secs(1), || {
        player.snapshot().pinned_device_reconnecting
    }));
    let mut aac_reborn = VirtualDeviceSpec::lossless_bt_aptx(false);
    aac_reborn.bluetooth_codec = Some(BluetoothCodec::Aac);
    aac_reborn.exclusive_ceiling = None;
    bus.add_device(aac_reborn);

    assert!(wait_until(Duration::from_secs(2), || {
        let s = player.snapshot();
        s.state == PlayerPlaybackState::Playing
            && s.signal_path.mode == SignalPathMode::FallbackShared
    }));
    assert!(
        bus.snapshot_captures()
            .iter()
            .all(|c| c.device_id != "vusb-dac"),
        "must not bounce to System default inside grace window"
    );
    assert!(notices_of_kind(&events, "pinned_disconnected_to_default").is_empty());
    assert!(notices_of_kind(&events, "pinned_reconnected").is_empty());
    assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);
}

#[test]
fn pinned_wired_device_disconnect_past_grace_falls_back_and_auto_reconnects() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::lossy_bt_aac(true),
        VirtualDeviceSpec::wired_usb_dac(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player
        .set_output(None, Some("vusb-dac".into()), true)
        .unwrap();
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();

    bus.remove_device("vusb-dac");
    assert!(wait_until(Duration::from_secs(2), || {
        let s = player.snapshot();
        s.state == PlayerPlaybackState::Playing && s.pinned_device_absent
    }));
    let fallback = player.snapshot();
    assert_eq!(fallback.device.as_deref(), Some("vusb-dac"));
    assert!(
        fallback
            .signal_path
            .session
            .as_ref()
            .is_some_and(|s| s.fallback_to_system_default)
    );
    assert_eq!(
        notices_of_kind(&events, "pinned_disconnected_to_default").len(),
        1
    );

    bus.add_device(VirtualDeviceSpec::wired_usb_dac(false));
    assert!(wait_until(Duration::from_secs(2), || {
        let s = player.snapshot();
        s.state == PlayerPlaybackState::Playing && !s.pinned_device_absent
    }));
    assert_eq!(notices_of_kind(&events, "pinned_reconnected").len(), 1);
}

#[test]
fn pinned_bluetooth_device_disconnect_past_grace_resets_to_system_default() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);
    let app = App::initialize_root(dir.path().join("data")).unwrap();

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(true),
        VirtualDeviceSpec::lossy_bt_aac(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let app_for_reset = app.clone();
    player.set_pin_cleared_handler(Arc::new(move |cleared_id| {
        let _ = super::controls::clear_persisted_pinned_device(&app_for_reset, cleared_id);
    }));
    let events = player.subscribe_raw_events();
    player
        .set_output(Some(&app), Some("vbt-lossy-aac".into()), true)
        .unwrap();
    assert_eq!(
        app.state().settings.audio_output_device_transport,
        Some(AudioTransportKind::Bluetooth)
    );
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();

    bus.remove_device("vbt-lossy-aac");
    assert!(wait_until(Duration::from_secs(2), || {
        let s = player.snapshot();
        s.state == PlayerPlaybackState::Playing && s.device.is_none()
    }));
    let reset = player.snapshot();
    assert!(reset.device.is_none());
    assert!(reset.device_name.is_none());
    assert!(!reset.pinned_device_absent);
    assert!(!reset.pinned_device_reconnecting);
    assert_eq!(
        reset
            .signal_path
            .session
            .as_ref()
            .and_then(|s| s.device_id.as_deref()),
        Some("vusb-dac")
    );
    assert!(
        reset
            .signal_path
            .session
            .as_ref()
            .is_some_and(|s| !s.fallback_to_system_default)
    );
    assert!(app.state().settings.audio_output_device.is_none());
    assert!(app.state().settings.audio_output_device_name.is_none());
    assert!(app.state().settings.audio_output_device_transport.is_none());
    let notes = notices_of_kind(&events, "pinned_disconnected_to_default");
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("Virtual BT Headphones (SBC/AAC)"))
    );

    // Reconnecting the Bluetooth device (not as OS default) must NOT hijack playback back.
    bus.add_device(VirtualDeviceSpec::lossy_bt_aac(false));
    std::thread::sleep(Duration::from_millis(80));
    let after = player.snapshot();
    assert!(after.device.is_none());
    assert_eq!(
        after
            .signal_path
            .session
            .as_ref()
            .and_then(|s| s.device_id.as_deref()),
        Some("vusb-dac")
    );
    assert!(notices_of_kind(&events, "pinned_reconnected").is_empty());
}

#[test]
fn pinned_bluetooth_device_disconnect_while_paused_and_idle_resets_to_system_default() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);
    let app = App::initialize_root(dir.path().join("data")).unwrap();

    // Case 1: Paused after playing on pinned Bluetooth device.
    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(true),
        VirtualDeviceSpec::lossy_bt_aac(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let app_for_reset = app.clone();
    player.set_pin_cleared_handler(Arc::new(move |cleared_id| {
        let _ = super::controls::clear_persisted_pinned_device(&app_for_reset, cleared_id);
    }));
    player
        .set_output(Some(&app), Some("vbt-lossy-aac".into()), true)
        .unwrap();
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    player.toggle_pause().unwrap();

    bus.remove_device("vbt-lossy-aac");
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().device.is_none()
    }));
    assert!(!player.snapshot().pinned_device_absent);
    assert!(app.state().settings.audio_output_device.is_none());

    // Case 2: Idle (no active playback) on pinned Bluetooth device.
    bus.add_device(VirtualDeviceSpec::lossy_bt_aac(false));
    player.stop().unwrap();
    player
        .set_output(Some(&app), Some("vbt-lossy-aac".into()), true)
        .unwrap();
    assert_eq!(player.snapshot().device.as_deref(), Some("vbt-lossy-aac"));
    bus.remove_device("vbt-lossy-aac");
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().device.is_none()
    }));
    assert!(app.state().settings.audio_output_device.is_none());
}

#[test]
fn pinned_wired_device_disconnect_while_paused_emits_notice_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("t1.flac");
    let f2 = dir.path().join("t2.flac");
    write_flac(&f1, 44_100, 16, 2.0);
    write_flac(&f2, 44_100, 16, 2.0);

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::lossy_bt_aac(true),
        VirtualDeviceSpec::wired_usb_dac(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player
        .set_output(None, Some("vusb-dac".into()), true)
        .unwrap();
    player
        .play_queue(
            vec![track(1, &f1, 44_100, 16), track(2, &f2, 44_100, 16)],
            0,
        )
        .unwrap();
    player.toggle_pause().unwrap();

    bus.remove_device("vusb-dac");
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().pinned_device_absent
    }));
    assert!(notices_of_kind(&events, "pinned_disconnected_to_default").is_empty());

    let resumed = player.toggle_pause().unwrap();
    assert_eq!(resumed.state, PlayerPlaybackState::Playing);
    assert!(resumed.pinned_device_absent);
    assert_eq!(
        notices_of_kind(&events, "pinned_disconnected_to_default").len(),
        1
    );

    // Subsequent track change while still absent must not duplicate the notice.
    player.next().unwrap();
    assert_eq!(
        notices_of_kind(&events, "pinned_disconnected_to_default").len(),
        1
    );
}

#[test]
fn pinned_grace_exposes_paused_state_and_play_or_next_cancels_wait() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("t1.flac");
    let f2 = dir.path().join("t2.flac");
    write_flac(&f1, 44_100, 16, 2.0);
    write_flac(&f2, 44_100, 16, 2.0);

    for action in ["play", "next", "stop", "set_output"] {
        let bus = VirtualAudioBus::new(vec![
            VirtualDeviceSpec::lossy_bt_aac(true),
            VirtualDeviceSpec::wired_usb_dac(false),
        ]);
        let player = Player::with_backend_timing(bus.clone(), Duration::from_secs(2), COOLDOWN);
        player
            .set_output(None, Some("vusb-dac".into()), true)
            .unwrap();
        player
            .play_queue(
                vec![track(1, &f1, 44_100, 16), track(2, &f2, 44_100, 16)],
                0,
            )
            .unwrap();
        bus.remove_device("vusb-dac");
        assert!(wait_until(Duration::from_secs(1), || {
            let s = player.snapshot();
            s.state == PlayerPlaybackState::Paused && s.pinned_device_reconnecting
        }));
        match action {
            "play" => {
                let s = player.toggle_pause().unwrap();
                assert!(!s.pinned_device_reconnecting && s.pinned_device_absent);
                assert_eq!(s.state, PlayerPlaybackState::Playing);
            }
            "next" => {
                let s = player.next().unwrap();
                assert!(!s.pinned_device_reconnecting && s.pinned_device_absent);
                assert_eq!(s.index, 1);
            }
            "stop" => {
                let s = player.stop().unwrap();
                assert!(!s.pinned_device_reconnecting);
                assert_eq!(s.state, PlayerPlaybackState::Idle);
            }
            "set_output" => {
                let s = player.set_output(None, None, true).unwrap();
                assert!(!s.pinned_device_reconnecting && !s.pinned_device_absent);
                assert!(s.device.is_none());
            }
            _ => unreachable!(),
        }
    }

    // Pressing Play during a Bluetooth grace window immediately resets the Bluetooth pin.
    let bt_bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(true),
        VirtualDeviceSpec::lossy_bt_aac(false),
    ]);
    let bt_player = Player::with_backend_timing(bt_bus.clone(), Duration::from_secs(2), COOLDOWN);
    bt_player
        .set_output(None, Some("vbt-lossy-aac".into()), true)
        .unwrap();
    bt_player
        .play_queue(vec![track(1, &f1, 44_100, 16)], 0)
        .unwrap();
    bt_bus.remove_device("vbt-lossy-aac");
    assert!(wait_until(Duration::from_secs(1), || {
        bt_player.snapshot().pinned_device_reconnecting
    }));
    let resumed = bt_player.toggle_pause().unwrap();
    assert_eq!(resumed.state, PlayerPlaybackState::Playing);
    assert!(resumed.device.is_none());
    assert!(!resumed.pinned_device_absent && !resumed.pinned_device_reconnecting);
}

#[test]
fn bt_hfp_rate_switch_recovers_repeatedly_after_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 3.0);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossy_bt_aac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    assert!(wait_until(Duration::from_secs(1), || {
        !bus.snapshot_captures().is_empty()
    }));

    for i in 1..=3 {
        let before = bus.snapshot_captures().len();
        bus.fault_active_sinks(&format!("HFP switch {i}"));
        assert!(wait_until(Duration::from_secs(1), || {
            bus.snapshot_captures().len() > before
                && player.snapshot().state == PlayerPlaybackState::Playing
        }));
        std::thread::sleep(COOLDOWN + Duration::from_millis(60));
    }

    // Two rapid faults inside cooldown stop playback cleanly.
    bus.fault_active_sinks("Rapid fault 1");
    assert!(wait_until(Duration::from_secs(1), || {
        bus.snapshot_captures().len() >= 5
    }));
    bus.fault_active_sinks("Rapid fault 2");
    assert!(wait_until(Duration::from_secs(1), || {
        player.snapshot().state == PlayerPlaybackState::Paused && player.snapshot().error.is_some()
    }));
}

#[test]
fn offline_pinned_wired_device_preserves_friendly_name_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);
    let app = App::initialize_root(dir.path().join("data")).unwrap();

    {
        let mut st = app.state();
        let mut patch = SettingsPatch::default();
        patch.audio_output_device = Some("vusb-dac".into());
        patch.audio_output_device_name = Some("FiiO K7 BT".into());
        patch.audio_output_device_transport = Some(AudioTransportKind::Wired);
        patch.bit_perfect_mode = Some(true);
        let next = st.settings.apply(&app.root, patch).unwrap();
        app.storage.save_settings(&next).unwrap();
        st.settings = next;
    }

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossy_bt_aac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    let settings_snap = {
        let s = app.state();
        (
            s.settings.audio_output_device.clone(),
            s.settings.audio_output_device_name.clone(),
            s.settings.bit_perfect_mode,
        )
    };
    player
        .set_output(Some(&app), settings_snap.0, settings_snap.2)
        .unwrap();
    let snap = player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    assert_eq!(snap.device_name.as_deref(), Some("FiiO K7 BT"));
    let fallback_notes = notices_of_kind(&events, "pinned_disconnected_to_default");
    assert_eq!(fallback_notes.len(), 1);
    assert!(
        fallback_notes[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("FiiO K7 BT"))
    );

    bus.add_device(VirtualDeviceSpec::wired_usb_dac(false));
    assert!(wait_until(Duration::from_secs(2), || {
        let s = player.snapshot();
        !s.pinned_device_absent
            && s.signal_path
                .session
                .as_ref()
                .is_some_and(|sess| sess.device_id.as_deref() == Some("vusb-dac"))
    }));
    let rec_notes = notices_of_kind(&events, "pinned_reconnected");
    assert_eq!(rec_notes.len(), 1);
    assert!(
        rec_notes[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("FiiO K7 BT"))
    );

    player.set_output(Some(&app), None, true).unwrap();
    assert!(app.state().settings.audio_output_device_name.is_none());
    assert!(app.state().settings.audio_output_device_transport.is_none());
}

#[test]
fn system_default_follows_bt_connect_and_disconnect_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 96_000, 24, 2.0);

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(true),
        VirtualDeviceSpec::lossy_bt_aac(false),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let events = player.subscribe_raw_events();
    player.set_output(None, None, true).unwrap();
    let s0 = player
        .play_queue(vec![track(1, &f, 96_000, 24)], 0)
        .unwrap();
    assert_eq!(s0.signal_path.mode, SignalPathMode::BitPerfect);

    bus.set_default("vbt-lossy-aac");
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().signal_path.mode == SignalPathMode::FallbackShared
    }));
    assert_eq!(notices_of_kind(&events, "fallback_shared").len(), 1);

    bus.set_default("vusb-dac");
    assert!(wait_until(Duration::from_secs(2), || {
        player.snapshot().signal_path.mode == SignalPathMode::BitPerfect
    }));
}

#[test]
fn pinned_device_persists_across_restart_until_manual_override() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossy_bt_aac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player
        .set_output(None, Some("vusb-dac".into()), true)
        .unwrap();
    let snap = player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    assert!(snap.pinned_device_absent);
    assert_eq!(snap.state, PlayerPlaybackState::Playing);

    // Manual override to System default cancels auto-reconnect on later arrival.
    player.set_output(None, None, true).unwrap();
    bus.add_device(VirtualDeviceSpec::wired_usb_dac(false));
    std::thread::sleep(Duration::from_millis(80));
    let after = player.snapshot();
    assert!(after.device.is_none());
    assert_eq!(after.signal_path.mode, SignalPathMode::FallbackShared);
}

#[test]
fn wired_usb_dac_with_bt_in_name_keeps_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 48_000, 24, 1.0);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::wired_usb_dac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player
        .set_output(None, Some("vusb-dac".into()), true)
        .unwrap();
    let s1 = player
        .play_queue(vec![track(1, &f, 48_000, 24)], 0)
        .unwrap();
    assert_eq!(s1.signal_path.mode, SignalPathMode::BitPerfect);

    bus.set_exclusive_blocked("vusb-dac", Some("In use by another app".into()));
    player.stop().unwrap();
    let s2 = player
        .play_queue(vec![track(1, &f, 48_000, 24)], 0)
        .unwrap();
    assert_eq!(s2.signal_path.mode, SignalPathMode::FallbackShared);
}

#[test]
fn zero_persistence_isolated_buses() {
    let bus_a = VirtualAudioBus::new(vec![VirtualDeviceSpec::lossy_bt_aac(true)]);
    let bus_b = VirtualAudioBus::new(vec![VirtualDeviceSpec::wired_usb_dac(true)]);
    assert_eq!(bus_a.list_devices().unwrap()[0].id, "vbt-lossy-aac");
    assert_eq!(bus_b.list_devices().unwrap()[0].id, "vusb-dac");
    assert!(
        NativeOutputBackend
            .list_devices()
            .unwrap_or_default()
            .iter()
            .all(|d| !d.id.starts_with("vbt-") && d.id != "vusb-dac")
    );
}

#[test]
fn virtual_audio_bus_evicts_closed_sinks_across_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("t1.flac");
    let f2 = dir.path().join("t2.flac");
    write_flac(&f1, 44_100, 16, 1.5);
    write_flac(&f2, 48_000, 24, 1.5);

    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::wired_usb_dac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player
        .set_output(None, Some("vusb-dac".into()), true)
        .unwrap();
    player
        .play_queue(
            vec![track(1, &f1, 44_100, 16), track(2, &f2, 48_000, 24)],
            0,
        )
        .unwrap();
    assert!(wait_until(Duration::from_secs(1), || {
        bus.active_sink_count() == 1
    }));

    for step in 0..20 {
        if step % 2 == 0 {
            player.next().unwrap();
        } else {
            player.previous().unwrap();
        }
        assert!(
            wait_until(Duration::from_secs(1), || bus.active_sink_count() == 1),
            "expected exactly 1 active sink after reopen {step}, got {}",
            bus.active_sink_count()
        );
    }

    let captures_before_fault = bus.snapshot_captures().len();
    bus.fault_active_sinks("Simulated rate switch");
    assert!(wait_until(Duration::from_secs(2), || {
        bus.snapshot_captures().len() > captures_before_fault && bus.active_sink_count() == 1
    }));

    player.stop().unwrap();
    assert!(
        wait_until(Duration::from_secs(1), || bus.active_sink_count() == 0),
        "expected 0 active sinks after stop, got {}",
        bus.active_sink_count()
    );
}

#[test]
#[ignore = "opt-in audible smoke test hard-capped at 15% gain"]
fn virtual_bt_audible_handoff_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("smoke.flac");
    write_flac(&f, 44_100, 16, 4.0);

    let bus = VirtualAudioBus::with_audible_passthrough(
        vec![
            VirtualDeviceSpec::wired_usb_dac(true),
            VirtualDeviceSpec::lossy_bt_aac(false),
            VirtualDeviceSpec::lossless_bt_aptx(false),
        ],
        MAX_AUDIBLE_TEST_GAIN,
    );
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    player.set_output(None, None, true).unwrap();
    player
        .play_queue(vec![track(1, &f, 44_100, 16)], 0)
        .unwrap();
    std::thread::sleep(Duration::from_millis(600));
    bus.set_default("vbt-lossy-aac");
    std::thread::sleep(Duration::from_millis(600));
    bus.set_default("vbt-lossless-aptx");
    std::thread::sleep(Duration::from_millis(600));
    bus.set_codec("vbt-lossless-aptx", BluetoothCodec::Aac);
    std::thread::sleep(Duration::from_millis(600));
    player.stop().unwrap();
}

#[test]
fn legacy_pinned_bluetooth_without_saved_transport_backfills_and_resets_across_relaunch() {
    use crate::storage::Storage;
    use tauri::ipc::Channel;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("profile");
    let app = App::initialize_root(root.clone()).unwrap();
    // Simulate pre-patch saved settings: pinned Bluetooth ID + name, missing transport kind.
    {
        let mut st = app.state();
        let mut patch = SettingsPatch::default();
        patch.audio_output_device = Some("vbt-lossy-aac".into());
        patch.audio_output_device_name = Some("AirPods Pro".into());
        let next = st.settings.apply(&app.root, patch).unwrap();
        assert!(next.audio_output_device_transport.is_none());
        app.storage.save_settings(&next).unwrap();
        st.settings = next;
    }

    let bus = VirtualAudioBus::new(vec![
        VirtualDeviceSpec::wired_usb_dac(false),
        VirtualDeviceSpec::lossy_bt_aac(true),
    ]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let app_for_reset = app.clone();
    player.set_pin_cleared_handler(Arc::new(move |cleared_id| {
        let _ = super::controls::clear_persisted_pinned_device(&app_for_reset, cleared_id);
    }));
    let initial = player.subscribe(&app, Channel::new(|_| Ok(()))).unwrap();
    assert_eq!(initial.device.as_deref(), Some("vbt-lossy-aac"));
    assert_eq!(
        app.state().settings.audio_output_device_transport,
        Some(AudioTransportKind::Bluetooth),
        "subscribe must backfill transport metadata for legacy pinned Bluetooth settings"
    );

    // Disconnect while idle (no track ever played) and verify both snapshot and SQLite reset.
    bus.remove_device("vbt-lossy-aac");
    assert!(
        wait_until(Duration::from_secs(2), || {
            player.snapshot().device.is_none()
        }),
        "disconnected legacy Bluetooth pin must reset to System default"
    );
    assert!(app.state().settings.audio_output_device.is_none());

    // Simulate relaunching the app with the Bluetooth device connected again.
    bus.add_device(VirtualDeviceSpec::lossy_bt_aac(true));
    let db_path = root.join("data").join("suonelo.sqlite3");
    let (_, reloaded_settings, _, _) = Storage::initialize(db_path).unwrap();
    assert!(
        reloaded_settings.audio_output_device.is_none(),
        "relaunch must stay on System default rather than reverting to disconnected Bluetooth device"
    );
    assert!(reloaded_settings.audio_output_device_name.is_none());
    assert!(reloaded_settings.audio_output_device_transport.is_none());
}

#[test]
fn pinned_bluetooth_stop_seek_and_shutdown_during_grace_persist_reset_to_system_default() {
    use crate::storage::Storage;

    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("t.flac");
    write_flac(&f, 44_100, 16, 2.0);
    let root = dir.path().join("profile");
    let app = App::initialize_root(root.clone()).unwrap();
    let db_path = root.join("data").join("suonelo.sqlite3");

    for action in ["stop", "seek", "shutdown"] {
        let bus = VirtualAudioBus::new(vec![
            VirtualDeviceSpec::wired_usb_dac(true),
            VirtualDeviceSpec::lossy_bt_aac(false),
        ]);
        let player = Player::with_backend_timing(bus.clone(), Duration::from_secs(2), COOLDOWN);
        let app_for_reset = app.clone();
        player.set_pin_cleared_handler(Arc::new(move |cleared_id| {
            let _ = super::controls::clear_persisted_pinned_device(&app_for_reset, cleared_id);
        }));
        player
            .set_output(Some(&app), Some("vbt-lossy-aac".into()), true)
            .unwrap();
        player
            .play_queue(vec![track(1, &f, 44_100, 16)], 0)
            .unwrap();
        bus.remove_device("vbt-lossy-aac");
        assert!(wait_until(Duration::from_secs(1), || {
            player.snapshot().pinned_device_reconnecting
        }));

        match action {
            "stop" => {
                let s = player.stop().unwrap();
                assert!(s.device.is_none(), "stop during BT grace must reset pin");
            }
            "seek" => {
                let s = player.seek(200).unwrap();
                assert!(s.device.is_none(), "seek during BT grace must reset pin");
            }
            "shutdown" => {
                // Mirror App::shutdown setting `state.closing = true` before stopping Player.
                app.state().closing = true;
                drop(player);
                app.state().closing = false;
            }
            _ => unreachable!(),
        }

        assert!(
            app.state().settings.audio_output_device.is_none(),
            "in-memory settings must clear Bluetooth pin after {action} during grace"
        );
        let (_, reloaded, _, _) = Storage::initialize(db_path.clone()).unwrap();
        assert!(
            reloaded.audio_output_device.is_none(),
            "persisted SQLite settings must clear Bluetooth pin after {action} during grace"
        );
    }
}

#[test]
fn offline_pinned_bluetooth_at_startup_resets_to_system_default() {
    use crate::storage::Storage;
    use tauri::ipc::Channel;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("profile");
    let app = App::initialize_root(root.clone()).unwrap();
    {
        let mut st = app.state();
        let mut patch = SettingsPatch::default();
        patch.audio_output_device = Some("vbt-lossy-aac".into());
        patch.audio_output_device_name = Some("AirPods Pro".into());
        patch.audio_output_device_transport = Some(AudioTransportKind::Bluetooth);
        let next = st.settings.apply(&app.root, patch).unwrap();
        app.storage.save_settings(&next).unwrap();
        st.settings = next;
    }

    // Launch with only the wired speaker present (AirPods disconnected while app was closed).
    let bus = VirtualAudioBus::new(vec![VirtualDeviceSpec::wired_usb_dac(true)]);
    let player = Player::with_backend_timing(bus.clone(), GRACE, COOLDOWN);
    let app_for_reset = app.clone();
    player.set_pin_cleared_handler(Arc::new(move |cleared_id| {
        let _ = super::controls::clear_persisted_pinned_device(&app_for_reset, cleared_id);
    }));
    let snap = player.subscribe(&app, Channel::new(|_| Ok(()))).unwrap();
    assert!(
        snap.device.is_none(),
        "disconnected pinned Bluetooth device must reset on startup"
    );
    assert!(app.state().settings.audio_output_device.is_none());
    let (_, reloaded, _, _) = Storage::initialize(root.join("data/suonelo.sqlite3")).unwrap();
    assert!(reloaded.audio_output_device.is_none());

    // Connecting AirPods later must not re-pin them.
    bus.add_device(VirtualDeviceSpec::lossy_bt_aac(false));
    std::thread::sleep(Duration::from_millis(80));
    assert!(player.snapshot().device.is_none());
}
