use super::{
    Player,
    dto::{LocalTrackEntry, SignalPathMode},
    output::{
        AudioFrames, AudioSink, GainPolicy, OpenedOutput, PcmTarget, SinkMeasurement, signal_path,
        write_pcm_bytes,
    },
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Counters {
    periods: AtomicU64,
    frames: AtomicU64,
    underruns: AtomicU64,
    late_micros: AtomicU64,
}
struct PacedSink {
    counters: Arc<Counters>,
    deadline: Option<Instant>,
    submitted: u64,
}
impl AudioSink for PacedSink {
    fn measurement(&self) -> SinkMeasurement {
        SinkMeasurement {
            submitted_frames: self.submitted,
            downstream_queue_frames: Some(0),
            device_position_frames: Some(self.submitted),
            period_frames: 480,
            underruns: self.counters.underruns.load(Ordering::Relaxed),
            ..Default::default()
        }
    }
    fn write(
        &mut self,
        frames: AudioFrames<'_>,
        volume: &AtomicU32,
        cancel: &AtomicBool,
    ) -> Result<usize, String> {
        if cancel.load(Ordering::Acquire) {
            return Ok(0);
        }
        let now = Instant::now();
        let count = frames.frame_count(2).min(480);
        if let Some(deadline) = self.deadline {
            let late = now.saturating_duration_since(deadline).as_micros() as u64;
            self.counters.late_micros.fetch_max(late, Ordering::Relaxed);
            if late > 10_000 {
                self.counters.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        let mut bytes = [0; 480 * 2 * 4];
        write_pcm_bytes(
            &mut bytes[..count * 2 * 4],
            frames,
            0,
            count,
            2,
            PcmTarget::S24In32MsbLe,
            GainPolicy::Preserve.with_target(volume),
        );
        let end = now + Duration::from_secs_f64(count as f64 / 48_000.0);
        if let Some(delay) = end.checked_duration_since(Instant::now()) {
            std::thread::sleep(delay);
        }
        self.deadline = Some(end);
        self.submitted += count as u64;
        self.counters.periods.fetch_add(1, Ordering::Relaxed);
        self.counters
            .frames
            .fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
    fn pause(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        self.deadline = None;
        Ok(())
    }
    fn drain(&mut self, _: &AtomicBool) -> Result<(), String> {
        Ok(())
    }
}

pub(crate) struct SoftwarePlayback {
    player: Player,
    counters: Arc<Counters>,
    _directory: tempfile::TempDir,
}
impl SoftwarePlayback {
    pub fn start() -> Self {
        let directory = tempfile::tempdir().expect("qualification temp dir");
        let path = directory.path().join("real-decoder.flac");
        super::tests::write_test_flac(&path, 30);
        let counters = Arc::new(Counters::default());
        let sink_counters = counters.clone();
        let player = Player::with_opener(Arc::new(move |request| {
            Ok(OpenedOutput {
                sink: Box::new(PacedSink {
                    counters: sink_counters.clone(),
                    deadline: None,
                    submitted: 0,
                }),
                signal_path: signal_path(request, SignalPathMode::Shared, None),
                volume_control: None,
                initial_volume: None,
                external_volume: None,
            })
        }));
        player
            .play_queue(
                vec![LocalTrackEntry {
                    job_id: 1,
                    file_id: 1,
                    path: path.to_string_lossy().into_owned(),
                    title: "Qualification FLAC".into(),
                    artist: "Generated".into(),
                    album: "Software load".into(),
                    thumbnail: None,
                    duration_secs: 30,
                    bit_depth: Some(24),
                    sample_rate: Some(48_000.0),
                    is_preview: false,
                }],
                0,
            )
            .expect("qualification playback start");
        let deadline = Instant::now() + Duration::from_secs(2);
        while counters.periods.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        Self {
            player,
            counters,
            _directory: directory,
        }
    }
    pub fn finish(self) -> serde_json::Value {
        self.player.stop().expect("qualification stop");
        tokio::runtime::Runtime::new()
            .expect("qualification tokio runtime")
            .block_on(self.player.shutdown());
        json!({"softwarePeriods":self.counters.periods.load(Ordering::Relaxed),"sourceFramesPacked":self.counters.frames.load(Ordering::Relaxed),
            "periodFrames":480,"periodUnderruns":self.counters.underruns.load(Ordering::Relaxed),
            "maximumSchedulingLatenessMs":self.counters.late_micros.load(Ordering::Relaxed) as f64/1000.0,
            "scope":"actual Player transport + real30sFLAC decoder + outputowner + paced softwaresink; SinkMeasurement period-underrun counter; no physical endpoint"})
    }
}
