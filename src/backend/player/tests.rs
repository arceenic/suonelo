use super::dto::{LocalTrackEntry, PlayerEvent, PlayerPlaybackState, SignalPathMode};
use super::output::{
    AudioFrames, AudioSink, EXCLUSIVE_FALLBACK_REASON, GainPolicy, OpenedOutput, OutputRequest,
    PcmTarget, signal_path, write_pcm_bytes,
};
use super::{Player, SinkOpener};
use crate::app::App;
use crate::qobuz::ResourceKind;
use crate::queue::{FileDto, FileKind, FilePhase, JobDto, JobMode, Status};
use decibri_decode::{AudioSpec, FlacWriter};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};

#[derive(Default)]
struct MockRig {
    active_locks: AtomicUsize,
    max_locks: AtomicUsize,
    reject_exclusive: AtomicBool,
    pauses: AtomicUsize,
    resumes: AtomicUsize,
    flushes: AtomicUsize,
    drains: AtomicUsize,
    requests: Mutex<Vec<OutputRequest>>,
}

struct MockSink {
    rig: Arc<MockRig>,
    has_lock: bool,
}

impl AudioSink for MockSink {
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        _volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> std::result::Result<usize, String> {
        let count = frames.frame_count(2);
        if !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(4));
        }
        Ok(count)
    }
    fn pause(&mut self) -> std::result::Result<(), String> {
        self.rig.pauses.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn resume(&mut self) -> std::result::Result<(), String> {
        self.rig.resumes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn flush(&mut self) -> std::result::Result<(), String> {
        self.rig.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn drain(&mut self, _cancel: &AtomicBool) -> std::result::Result<(), String> {
        self.rig.drains.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for MockSink {
    fn drop(&mut self) {
        if self.has_lock {
            self.rig.active_locks.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn mock_opener(rig: Arc<MockRig>) -> SinkOpener {
    Arc::new(move |req: &OutputRequest| {
        rig.requests.lock().unwrap().push(req.clone());
        let (mode, reason, locked) = if req.bit_perfect && req.is_lossless {
            if rig.reject_exclusive.load(Ordering::Relaxed) {
                (
                    SignalPathMode::FallbackShared,
                    Some(EXCLUSIVE_FALLBACK_REASON.into()),
                    false,
                )
            } else {
                let now = rig.active_locks.fetch_add(1, Ordering::SeqCst) + 1;
                rig.max_locks.fetch_max(now, Ordering::SeqCst);
                (SignalPathMode::BitPerfect, None, true)
            }
        } else {
            (SignalPathMode::Shared, None, false)
        };
        Ok(OpenedOutput {
            sink: Box::new(MockSink {
                rig: rig.clone(),
                has_lock: locked,
            }),
            signal_path: signal_path(req, mode, reason),
            volume_control: None,
            initial_volume: None,
            external_volume: None,
        })
    })
}

pub(super) fn write_test_flac(path: &Path, secs: usize) {
    let rate = 48_000_u32;
    let total = secs * rate as usize;
    let mut samples = Vec::with_capacity(total * 2);
    for i in 0..total {
        let s = ((i % 256) as f32 / 256.0) * 0.25;
        samples.push(s);
        samples.push(-s);
    }
    let bytes = FlacWriter::new(AudioSpec::new(rate, 2), 24)
        .with_level(0)
        .to_bytes(&samples)
        .unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn file_dto(
    id: u64,
    kind: FileKind,
    status: Status,
    path: Option<&Path>,
    quality: Option<&str>,
) -> FileDto {
    FileDto {
        id,
        kind,
        title: format!("Track {id}"),
        album: Some("Test Album".into()),
        edition: None,
        disc: Some(1),
        status,
        progress: Some(100),
        generation: 1,
        attempt: 1,
        phase: FilePhase::Completed,
        received_bytes: 100,
        total_bytes: Some(100),
        final_size_bytes: Some(100),
        quality: quality.map(str::to_string),
        path: path.map(Path::to_path_buf),
        conflict_path: None,
        replacement_token: None,
        reason: None,
        reused: false,
        independent_retry: false,
        lyrics: None,
    }
}

#[test]
fn list_devices_and_bit_perfect_zero_dbfs_invariant() {
    assert!(Player::new().devices().is_ok());
    let samples = [0x0012_3456_i32, -0x0023_4567_i32];
    let frames = AudioFrames::I32 {
        samples: &samples,
        bits_per_sample: 24,
    };
    let (vol_full, vol_low) = (
        AtomicU32::new(1.0_f32.to_bits()),
        AtomicU32::new(0.25_f32.to_bits()),
    );

    let (mut bp_full, mut bp_low) = (vec![0_u8; 6], vec![0_u8; 6]);
    write_pcm_bytes(
        &mut bp_full,
        frames,
        0,
        1,
        2,
        PcmTarget::S24PackedLe,
        GainPolicy::Preserve.with_target(&vol_full),
    );
    write_pcm_bytes(
        &mut bp_low,
        frames,
        0,
        1,
        2,
        PcmTarget::S24PackedLe,
        GainPolicy::Preserve.with_target(&vol_low),
    );
    assert_eq!(
        bp_full, bp_low,
        "bit-perfect 24-bit integer path must stay 0 dBFS regardless of volume"
    );

    let (mut sh_full, mut sh_low) = (vec![0_u8; 8], vec![0_u8; 8]);
    write_pcm_bytes(
        &mut sh_full,
        frames,
        0,
        1,
        2,
        PcmTarget::F32Le,
        GainPolicy::Shared.with_target(&vol_full),
    );
    write_pcm_bytes(
        &mut sh_low,
        frames,
        0,
        1,
        2,
        PcmTarget::F32Le,
        GainPolicy::Shared.with_target(&vol_low),
    );
    assert_ne!(
        sh_full, sh_low,
        "shared float path must apply software volume"
    );

    // 16-bit PCM zero-padded into 24-bit packed container must shift left by 8 bits
    let s16 = [0x1234_i32, -0x0100_i32];
    let frames16 = AudioFrames::I32 {
        samples: &s16,
        bits_per_sample: 16,
    };
    let mut packed24 = vec![0_u8; 6];
    write_pcm_bytes(
        &mut packed24,
        frames16,
        0,
        1,
        2,
        PcmTarget::S24PackedLe,
        GainPolicy::Preserve.with_target(&vol_low),
    );
    assert_eq!(&packed24[0..3], &[0x00, 0x34, 0x12]);
    assert_eq!(&packed24[3..6], &[0x00, 0x00, 0xff]);
}

#[tokio::test]
async fn live_volume_skips_disk_persist_and_track_artwork_reads_embedded_cover() {
    use lofty::config::WriteOptions;
    use lofty::file::AudioFile as _;
    use lofty::picture::{MimeType, Picture, PictureType};
    use lofty::prelude::TaggedFileExt as _;
    use lofty::tag::Tag;

    let dir = tempfile::tempdir().unwrap();
    let flac = dir.path().join("art.flac");
    write_test_flac(&flac, 1);

    // Embed a valid 1x1 PNG cover into the FLAC file
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let mut tagged = lofty::read_from_path(&flac).unwrap();
    if tagged.primary_tag().is_none() {
        tagged.insert_tag(Tag::new(tagged.primary_tag_type()));
    }
    let tag = tagged.primary_tag_mut().unwrap();
    tag.push_picture(
        Picture::unchecked(png_bytes.to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build(),
    );
    tagged.save_to_path(&flac, WriteOptions::default()).unwrap();

    let app = App::initialize_root(dir.path().join("data")).unwrap();
    let live_calls = Arc::new(Mutex::new(Vec::<f32>::new()));
    let live_calls_c = live_calls.clone();
    let rig = Arc::new(MockRig::default());
    let rig_c = rig.clone();
    let opener: SinkOpener = Arc::new(move |req: &OutputRequest| {
        let mut out = mock_opener(rig_c.clone())(req)?;
        let sink_calls = live_calls_c.clone();
        out.volume_control = Some(Arc::new(move |v| sink_calls.lock().unwrap().push(v)));
        Ok(out)
    });
    let player = Player::with_opener(opener);
    let entry = LocalTrackEntry {
        job_id: 7,
        file_id: 9,
        path: flac.to_string_lossy().into_owned(),
        title: "Art".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        thumbnail: None,
        duration_secs: 1,
        bit_depth: Some(24),
        sample_rate: Some(48_000.0),
        is_preview: false,
    };
    let _ = player.play_queue(vec![entry], 0).unwrap();

    let initial_saved = app.state().settings.player_volume;
    let snap = player
        .set_volume_with_persist(Some(&app), 0.22, false)
        .unwrap();
    assert!((snap.volume - 0.22).abs() < 1e-6);
    assert!(
        (app.state().settings.player_volume - initial_saved).abs() < 1e-6,
        "live drag must skip SQLite persist"
    );
    assert!(
        live_calls
            .lock()
            .unwrap()
            .iter()
            .any(|&v| (v - 0.22).abs() < 1e-6)
    );

    let _ = player
        .set_volume_with_persist(Some(&app), 0.44, true)
        .unwrap();
    assert!((app.state().settings.player_volume - 0.44).abs() < 1e-6);

    let embedded = player
        .track_artwork(&app, 7, 9)
        .unwrap()
        .expect("embedded PNG artwork");
    assert!(embedded.starts_with("data:image/png;base64,"));

    player.shutdown().await;
    app.shutdown().await;
}

#[tokio::test]
async fn play_release_job_transport_and_previous_threshold() {
    let dir = tempfile::tempdir().unwrap();
    let t1 = dir.path().join("01.flac");
    let t2 = dir.path().join("02.flac");
    let cover = dir.path().join("cover.jpg");
    write_test_flac(&t1, 5);
    write_test_flac(&t2, 5);
    std::fs::write(&cover, b"jpg").unwrap();

    let app = App::initialize_root(dir.path().join("data")).unwrap();
    let events: Arc<Mutex<Vec<PlayerEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = events.clone();
    let ch = Channel::new(move |body: InvokeResponseBody| {
        if let InvokeResponseBody::Json(raw) = body
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && val.get("kind").and_then(|k| k.as_str()) == Some("snapshot")
        {
            let _ = ev_sink.lock().map(|mut v| {
                v.push(super::dto::PlayerEvent::Tick(super::dto::PlayerTick {
                    command_id: 0,
                    generation: 0,
                    track: None,
                    clock: Default::default(),
                    position_ms: 0,
                }))
            });
        }
        Ok(())
    });

    let rig = Arc::new(MockRig::default());
    let player = Player::with_opener(mock_opener(rig.clone()));
    let _ = player.subscribe(&app, ch).unwrap();
    assert!(player.play_release_from(&app, 999, 1).is_err());

    let job = JobDto {
        id: 1,
        url: "https://qobuz.com/album/1".into(),
        title: "Moonlight".into(),
        subtitle: "Artist Name \u{00b7} Album".into(),
        edition: None,
        mode: JobMode::Audio,
        generation: 1,
        progress: Some(80),
        clearable: true,
        thumbnail: None,
        resource_kind: ResourceKind::Album,
        status: Status::Downloading,
        reason: None,
        drive_blocked: false,
        can_retry: false,
        files: vec![
            file_dto(10, FileKind::Artwork, Status::Completed, Some(&cover), None),
            file_dto(
                11,
                FileKind::Audio,
                Status::Downloading,
                Some(&t1),
                Some("FLAC · 24-bit / 48 kHz"),
            ),
            file_dto(
                12,
                FileKind::Audio,
                Status::Completed,
                Some(&t1),
                Some("FLAC · 24-bit / 48 kHz"),
            ),
            file_dto(
                13,
                FileKind::Audio,
                Status::Completed,
                Some(&t2),
                Some("FLAC · 24-bit / 48 kHz"),
            ),
        ],
    };

    assert!(
        player
            .play_release_job(&job, 11, super::library::PinnedOutput::default(), 0.7)
            .is_err()
    );
    let snap = player
        .play_release_job(&job, 13, super::library::PinnedOutput::default(), 0.7)
        .unwrap();
    assert_eq!(snap.queue.len(), 2);
    assert_eq!(snap.queue[0].file_id, 12);
    assert_eq!(snap.queue[1].file_id, 13);
    assert_eq!(snap.index, 1);
    assert_eq!(snap.state, PlayerPlaybackState::Playing);
    assert_eq!(snap.queue[1].artist, "Artist Name");

    let snap = player.toggle_pause().unwrap();
    assert_eq!(snap.state, PlayerPlaybackState::Paused);
    assert_eq!(rig.pauses.load(Ordering::Relaxed), 1);

    let snap = player.toggle_pause().unwrap();
    assert_eq!(snap.state, PlayerPlaybackState::Playing);
    assert_eq!(rig.resumes.load(Ordering::Relaxed), 1);

    let snap = player.seek(3_800).unwrap();
    assert_eq!(snap.position_ms, 3_800);
    let snap = player.previous().unwrap();
    assert_eq!(snap.index, 1);
    assert_eq!(snap.position_ms, 0);

    let snap = player.previous().unwrap();
    assert_eq!(snap.index, 0);
    let snap = player.next().unwrap();
    assert_eq!(snap.index, 1);

    let snap = player.stop().unwrap();
    assert_eq!(snap.state, PlayerPlaybackState::Idle);
    assert!(!events.lock().unwrap().is_empty());
    player.shutdown().await;
    app.shutdown().await;
}

#[tokio::test]
async fn set_output_preserves_position_falls_back_cleanly_and_shutdown_drops_lock() {
    let dir = tempfile::tempdir().unwrap();
    let flac = dir.path().join("track.flac");
    write_test_flac(&flac, 5);
    let app = App::initialize_root(dir.path().join("data")).unwrap();

    let rig = Arc::new(MockRig::default());
    let player = Player::with_opener(mock_opener(rig.clone()));
    let entry = LocalTrackEntry {
        job_id: 1,
        file_id: 1,
        path: flac.to_string_lossy().into_owned(),
        title: "One".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        thumbnail: None,
        duration_secs: 5,
        bit_depth: Some(24),
        sample_rate: Some(48_000.0),
        is_preview: false,
    };

    let snap = player.play_queue(vec![entry], 0).unwrap();
    assert_eq!(snap.signal_path.mode, SignalPathMode::Shared);
    let snap = player.seek(2_200).unwrap();
    assert_eq!(snap.position_ms, 2_200);

    let snap = player
        .set_output(Some(&app), Some("DAC-1".into()), true)
        .unwrap();
    assert_eq!(snap.signal_path.mode, SignalPathMode::ExclusiveUnverified);
    assert!(snap.signal_path.session.as_ref().unwrap().unity_gain);
    assert!(
        snap.signal_path
            .session
            .as_ref()
            .unwrap()
            .accepted_format
            .is_none()
    );
    assert!(
        snap.position_ms >= 2_200,
        "set_output must preserve current playback position"
    );
    assert_eq!(rig.active_locks.load(Ordering::SeqCst), 1);
    assert_eq!(rig.max_locks.load(Ordering::SeqCst), 1);

    let snap = player.set_volume(Some(&app), 0.35).unwrap();
    assert!((snap.volume - 0.35).abs() < 1e-6);
    {
        let s = app.state();
        assert_eq!(s.settings.audio_output_device.as_deref(), Some("DAC-1"));
        assert!(s.settings.bit_perfect_mode);
        assert!((s.settings.player_volume - 0.35).abs() < 1e-6);
    }

    rig.reject_exclusive.store(true, Ordering::Relaxed);
    let snap = player
        .set_output(Some(&app), Some("DAC-2".into()), true)
        .unwrap();
    assert_eq!(snap.signal_path.mode, SignalPathMode::FallbackShared);
    assert_eq!(
        snap.signal_path.fallback_reason.as_deref(),
        Some(EXCLUSIVE_FALLBACK_REASON)
    );
    assert_eq!(rig.active_locks.load(Ordering::SeqCst), 0);

    rig.reject_exclusive.store(false, Ordering::Relaxed);
    let _ = player
        .set_output(Some(&app), Some("DAC-1".into()), true)
        .unwrap();
    assert_eq!(rig.active_locks.load(Ordering::SeqCst), 1);
    player.shutdown().await;
    assert_eq!(player.snapshot().state, PlayerPlaybackState::Idle);
    assert_eq!(rig.active_locks.load(Ordering::SeqCst), 0);
    app.shutdown().await;
}

#[tokio::test]
async fn gapless_advance_reuses_sink_emits_ticks_and_previous_at_zero_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let short_a = dir.path().join("a.flac");
    let short_b = dir.path().join("b.flac");
    write_test_flac(&short_a, 1);
    write_test_flac(&short_b, 1);
    let app = App::initialize_root(dir.path().join("data")).unwrap();

    let kinds = Arc::new(Mutex::new(Vec::<String>::new()));
    let kinds_c = kinds.clone();
    let ch = Channel::new(move |body: InvokeResponseBody| {
        if let InvokeResponseBody::Json(raw) = body
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(k) = val.get("kind").and_then(|v| v.as_str())
        {
            kinds_c.lock().unwrap().push(k.to_string());
        }
        Ok(())
    });

    let rig = Arc::new(MockRig::default());
    let player = Player::with_opener(mock_opener(rig.clone()));
    let _ = player.subscribe(&app, ch).unwrap();
    let mk = |id, p: &Path| LocalTrackEntry {
        job_id: 1,
        file_id: id,
        path: p.to_string_lossy().into_owned(),
        title: format!("T{id}"),
        artist: "A".into(),
        album: "B".into(),
        thumbnail: None,
        duration_secs: 1,
        bit_depth: Some(24),
        sample_rate: Some(48_000.0),
        is_preview: false,
    };

    let snap = player
        .play_queue(vec![mk(1, &short_a), mk(2, &short_b)], 0)
        .unwrap();
    assert_eq!(snap.index, 0);
    let snap = player.seek(400).unwrap();
    assert_eq!(snap.position_ms, 400);
    let snap = player.previous().unwrap();
    assert_eq!(snap.index, 0);
    assert_eq!(snap.position_ms, 0);

    let advance_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while player.snapshot().index == 0
        && player.snapshot().state == PlayerPlaybackState::Playing
        && std::time::Instant::now() < advance_deadline
    {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        rig.requests.lock().unwrap().len(),
        1,
        "gapless track transition should reuse identical sink"
    );
    let end_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while player.snapshot().state != PlayerPlaybackState::Idle
        && std::time::Instant::now() < end_deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(player.snapshot().state, PlayerPlaybackState::Idle);
    assert!(rig.drains.load(Ordering::Relaxed) >= 1);
    {
        let seen = kinds.lock().unwrap();
        assert!(seen.iter().any(|k| k == "snapshot"));
        assert!(seen.iter().any(|k| k == "tick"));
    }
    player.shutdown().await;
    app.shutdown().await;
}

#[path = "contract_tests.rs"]
mod contracts;
