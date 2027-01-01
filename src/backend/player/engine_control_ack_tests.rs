use crate::player::{
    blocks::TransportToken,
    control::ControlSignal,
    dto::{PlayerTrackIdentity, SignalPathMode},
    ledger::{PresentationLedger, Segment},
    output::{
        AudioFrames, AudioSink, OpenedOutput, OutputRequest, SinkMeasurement, owner::OutputOwner,
        signal_path,
    },
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64},
    mpsc,
};
use std::time::Duration;

struct FlushSink {
    flushed: bool,
    query: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
}

impl AudioSink for FlushSink {
    fn write(
        &mut self,
        _: AudioFrames<'_>,
        _: &AtomicU32,
        _: &AtomicBool,
    ) -> Result<usize, String> {
        unreachable!("paused control fixture")
    }
    fn pause(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn flush(&mut self) -> Result<(), String> {
        self.flushed = true;
        Ok(())
    }
    fn drain(&mut self, _: &AtomicBool) -> Result<(), String> {
        Ok(())
    }
    fn measurement(&self) -> SinkMeasurement {
        if self.flushed
            && let Some((entered, release)) = self.query.lock().unwrap().take()
        {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        SinkMeasurement {
            submitted_frames: if self.flushed { 0 } else { 1_000 },
            downstream_queue_frames: Some(0),
            ..Default::default()
        }
    }
}

#[test]
fn flush_ack_waits_for_reset_measurement_before_projecting_a_new_seek_origin() {
    let (entered, entered_rx) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel(1);
    let barrier = Mutex::new(Some((entered, release_rx)));
    let owner = OutputOwner::new(
        Arc::new(move |request| {
            Ok(OpenedOutput {
                sink: Box::new(FlushSink {
                    flushed: false,
                    query: Mutex::new(barrier.lock().unwrap().take()),
                }),
                signal_path: signal_path(request, SignalPathMode::Shared, None),
                volume_control: None,
                initial_volume: None,
                external_volume: None,
            })
        }),
        Arc::new(ControlSignal::new()),
        Arc::new(AtomicU64::new(1)),
        Arc::new(AtomicU32::new(1.0_f32.to_bits())),
    );
    let request = OutputRequest {
        device_id: None,
        bit_perfect: false,
        sample_rate: 44_100,
        channels: 2,
        bits_per_sample: 24,
        is_lossless: true,
        is_preview: false,
    };
    let accepted = owner.open(&request, 1).unwrap();
    assert_eq!(accepted.sink.measurement().submitted_frames, 1_000);
    let track = PlayerTrackIdentity {
        job_id: 1,
        file_id: 1,
    };
    let token = TransportToken {
        command_id: 1,
        generation: 2,
        track,
    };
    let (done, done_rx) = mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || {
        accepted.sink.flush(token).unwrap();
        done.send(accepted.sink.measurement()).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        done_rx.recv_timeout(Duration::from_millis(40)).is_err(),
        "flush cannot ACK while its reset query is outstanding"
    );
    release.send(()).unwrap();
    let measurement = done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(measurement.submitted_frames, 0);
    let ledger = PresentationLedger::new(Segment {
        marker: 0,
        origin: 44,
        rate: 44_100,
        total: None,
        index: 0,
        duration_ms: 1_000,
        generation: 2,
        track,
        signal_path: Default::default(),
    });
    assert_eq!(ledger.project(measurement, 44_100).1.source_frame, Some(44));
    thread.join().unwrap();
}
