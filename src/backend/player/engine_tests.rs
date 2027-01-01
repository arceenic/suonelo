use super::control::ControlSignal;
use super::decoder::PlayerDecoder;
use super::dto::{LocalTrackEntry, PlayerPlaybackState, SignalPathMode};
use super::output::{AudioFrames, AudioSink, OpenedOutput, SinkMeasurement, signal_path};
use super::tests::write_test_flac;
use super::{Player, SinkOpener};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

struct Rig {
    samples: Mutex<Vec<i32>>,
    first: Mutex<Option<mpsc::SyncSender<()>>>,
    block_first: bool,
    drops: AtomicUsize,
    fail_writes: AtomicBool,
    fail_pause: AtomicBool,
    unknown_measurement: AtomicBool,
    flush_barrier: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
    measurement_barrier: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
    owner_threads: Mutex<Vec<std::thread::ThreadId>>,
}
struct Sink {
    rig: Arc<Rig>,
    control: Option<Arc<ControlSignal>>,
    submitted: u64,
}
impl AudioSink for Sink {
    fn attach_control(&mut self, control: Arc<ControlSignal>) {
        self.control = Some(control);
    }
    fn measurement(&self) -> SinkMeasurement {
        if self.rig.unknown_measurement.load(Ordering::Acquire) {
            return SinkMeasurement::default();
        }
        if let Some((entered, release)) = self.rig.measurement_barrier.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        SinkMeasurement {
            submitted_frames: self.submitted,
            downstream_queue_frames: Some(0),
            period_frames: 480,
            ..Default::default()
        }
    }
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        _: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        if self.rig.fail_writes.load(Ordering::Acquire) {
            return Err("Injected device loss.".into());
        }
        let first = self.rig.first.lock().unwrap().take();
        let count = if first.is_some() && self.rig.block_first {
            3
        } else {
            frames.frame_count(2)
        };
        if let AudioFrames::I32 { samples, .. } = frames {
            self.rig
                .samples
                .lock()
                .unwrap()
                .extend_from_slice(&samples[..count * 2]);
        }
        self.submitted += count as u64;
        if let Some(sender) = first {
            let _ = sender.send(());
            if self.rig.block_first {
                while !cancel.load(Ordering::Acquire) {
                    self.control.as_ref().unwrap().wait(Duration::from_secs(1));
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(count)
    }
    fn pause(&mut self) -> Result<(), String> {
        if self.rig.fail_pause.load(Ordering::Acquire) {
            Err("Device cannot retain queued audio while paused.".into())
        } else {
            Ok(())
        }
    }
    fn resume(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        if let Some((entered, release)) = self.rig.flush_barrier.lock().unwrap().take() {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        self.submitted = 0;
        Ok(())
    }
    fn drain(&mut self, _: &AtomicBool) -> Result<(), String> {
        Ok(())
    }
    fn close(&mut self) -> Result<(), String> {
        Ok(())
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        self.rig
            .owner_threads
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        self.rig.drops.fetch_add(1, Ordering::Release);
    }
}
fn rig(block_first: bool) -> (Arc<Rig>, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::sync_channel(1);
    (
        Arc::new(Rig {
            samples: Mutex::new(Vec::new()),
            first: Mutex::new(Some(tx)),
            block_first,
            drops: AtomicUsize::new(0),
            fail_writes: AtomicBool::new(false),
            fail_pause: AtomicBool::new(false),
            unknown_measurement: AtomicBool::new(false),
            flush_barrier: Mutex::new(None),
            measurement_barrier: Mutex::new(None),
            owner_threads: Mutex::new(Vec::new()),
        }),
        rx,
    )
}
fn opener(rig: Arc<Rig>) -> SinkOpener {
    Arc::new(move |request| {
        rig.owner_threads
            .lock()
            .unwrap()
            .push(std::thread::current().id());
        Ok(OpenedOutput {
            sink: Box::new(Sink {
                rig: rig.clone(),
                control: None,
                submitted: 0,
            }),
            signal_path: signal_path(request, SignalPathMode::Shared, None),
            volume_control: None,
            initial_volume: None,
            external_volume: None,
        })
    })
}
fn entry(path: &std::path::Path, file_id: u64) -> LocalTrackEntry {
    LocalTrackEntry {
        job_id: 1,
        file_id,
        path: path.to_string_lossy().into_owned(),
        title: "Fixture".into(),
        artist: "Fixture".into(),
        album: "Fixture".into(),
        thumbnail: None,
        duration_secs: 5,
        bit_depth: Some(24),
        sample_rate: Some(48_000.0),
        is_preview: false,
    }
}
fn wait_for(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !predicate() {
        assert!(Instant::now() < end, "condition did not become ready");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn record_snapshots(player: &Player) -> Arc<Mutex<Vec<serde_json::Value>>> {
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let recorded = snapshots.clone();
    let channel = tauri::ipc::Channel::<super::dto::PlayerEvent>::new(move |body| {
        if let tauri::ipc::InvokeResponseBody::Json(json) = body {
            let event: serde_json::Value = serde_json::from_str(&json).unwrap();
            if event["kind"] == "snapshot" {
                recorded.lock().unwrap().push(event["data"].clone());
            }
        }
        Ok(())
    });
    player.shared.channels.lock().unwrap().push(channel);
    snapshots
}

#[test]
fn partial_tail_survives_pause_and_native_handles_stay_on_owner_thread() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tail.flac");
    write_test_flac(&path, 5);
    let mut reference = PlayerDecoder::open(&path).unwrap();
    let expected = match reference.next_chunk(480).unwrap().unwrap() {
        AudioFrames::I32 { samples, .. } => samples.to_vec(),
        _ => panic!("integer source"),
    };
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        player.toggle_pause().unwrap().state,
        PlayerPlaybackState::Paused
    );
    assert_eq!(rig.samples.lock().unwrap().len(), 6);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        rig.samples.lock().unwrap().len(),
        6,
        "paused output must be silent"
    );
    player.toggle_pause().unwrap();
    wait_for(|| rig.samples.lock().unwrap().len() >= expected.len());
    player.stop().unwrap();
    assert_eq!(&rig.samples.lock().unwrap()[..expected.len()], expected);
    let threads = rig.owner_threads.lock().unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(
        threads[0], threads[1],
        "creation and destruction have the same owner"
    );
    assert_ne!(threads[0], std::thread::current().id());
}

#[test]
fn stop_supersedes_blocked_open_and_late_result_never_installs() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("open.flac");
    write_test_flac(&path, 5);
    let (rig, _) = rig(false);
    let base = opener(rig.clone());
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let release = Mutex::new(release_rx);
    let player = Arc::new(Player::with_opener(Arc::new(move |request| {
        entered_tx.send(()).unwrap();
        release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        base(request)
    })));
    let target = player.clone();
    let track = entry(&path, 1);
    let load = std::thread::spawn(move || target.play_queue(vec![track], 0));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let stopped = player.stop().unwrap();
    assert_eq!(stopped.state, PlayerPlaybackState::Idle);
    assert!(stopped.signal_path.session.is_none());
    release_tx.send(()).unwrap();
    assert_eq!(load.join().unwrap().unwrap_err().code, "player_superseded");
    wait_for(|| rig.drops.load(Ordering::Acquire) == 1);
    assert_eq!(player.snapshot().state, PlayerPlaybackState::Idle);
}

#[tokio::test]
async fn shutdown_wakes_full_pipeline_and_joins_both_owners() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("full.flac");
    write_test_flac(&path, 5);
    let (rig, entered) = rig(true);
    let player = Player::with_opener(opener(rig.clone()));
    player.play_queue(vec![entry(&path, 1)], 0).unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    // One slot is held in the interrupted native write and the other is published;
    // the producer cannot obtain another slot and parks until shutdown control.
    wait_for(|| player.shared.producer_waits.load(Ordering::Acquire) > 0);
    tokio::time::timeout(Duration::from_secs(2), player.shutdown())
        .await
        .unwrap();
    assert_eq!(rig.drops.load(Ordering::Acquire), 1);
    assert_eq!(player.snapshot().state, PlayerPlaybackState::Idle);
    assert!(
        player.toggle_pause().is_err(),
        "shutdown closes command admission"
    );
}

#[path = "engine_boundary_tests.rs"]
mod boundaries;
#[path = "engine_open_transition_tests.rs"]
mod open_transitions;
#[path = "engine_race_tests.rs"]
mod races;
#[path = "engine_seek_tests.rs"]
mod seeks;
#[path = "engine_unknown_length_tests.rs"]
mod unknown_length;

#[path = "engine_sleep_tests.rs"]
mod sleep;

#[path = "engine_control_ack_tests.rs"]
mod control_ack;
