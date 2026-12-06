use super::SinkMeasurement;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
const UNKNOWN: u64 = u64::MAX;

pub(super) struct Measurements {
    revision: AtomicU64,
    submitted: AtomicU64,
    queued: AtomicU64,
    position: AtomicU64,
    period: AtomicU32,
    delay: AtomicU64,
    lookahead: AtomicU64,
    converter_block: AtomicU32,
    underruns: AtomicU64,
    low: AtomicU32,
    high: AtomicU32,
    pub(super) error: Mutex<Option<String>>,
}
impl Measurements {
    pub(super) fn new() -> Self {
        Self {
            revision: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
            queued: AtomicU64::new(UNKNOWN),
            position: AtomicU64::new(UNKNOWN),
            period: AtomicU32::new(0),
            delay: AtomicU64::new(0),
            lookahead: AtomicU64::new(0),
            converter_block: AtomicU32::new(0),
            underruns: AtomicU64::new(0),
            low: AtomicU32::new(0),
            high: AtomicU32::new(0),
            error: Mutex::new(None),
        }
    }
    pub(super) fn publish(&self, measurement: SinkMeasurement) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.submitted
            .store(measurement.submitted_frames, Ordering::Relaxed);
        self.queued.store(
            measurement.downstream_queue_frames.unwrap_or(UNKNOWN),
            Ordering::Relaxed,
        );
        self.position.store(
            measurement.device_position_frames.unwrap_or(UNKNOWN),
            Ordering::Relaxed,
        );
        self.period
            .store(measurement.period_frames, Ordering::Relaxed);
        self.delay
            .store(measurement.converter_delay_frames, Ordering::Relaxed);
        self.lookahead
            .store(measurement.converter_lookahead_frames, Ordering::Relaxed);
        self.converter_block
            .store(measurement.converter_block_frames, Ordering::Relaxed);
        self.underruns
            .store(measurement.underruns, Ordering::Relaxed);
        self.low
            .store(measurement.low_watermark_frames, Ordering::Relaxed);
        self.high
            .store(measurement.high_watermark_frames, Ordering::Relaxed);
        self.revision.fetch_add(1, Ordering::Release);
    }
    pub(super) fn read(&self) -> SinkMeasurement {
        loop {
            let revision = self.revision.load(Ordering::Acquire);
            if revision & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let queued = self.queued.load(Ordering::Relaxed);
            let position = self.position.load(Ordering::Relaxed);
            let measurement = SinkMeasurement {
                submitted_frames: self.submitted.load(Ordering::Relaxed),
                downstream_queue_frames: (queued != UNKNOWN).then_some(queued),
                device_position_frames: (position != UNKNOWN).then_some(position),
                period_frames: self.period.load(Ordering::Relaxed),
                converter_delay_frames: self.delay.load(Ordering::Relaxed),
                converter_lookahead_frames: self.lookahead.load(Ordering::Relaxed),
                converter_block_frames: self.converter_block.load(Ordering::Relaxed),
                underruns: self.underruns.load(Ordering::Relaxed),
                low_watermark_frames: self.low.load(Ordering::Relaxed),
                high_watermark_frames: self.high.load(Ordering::Relaxed),
            };
            if self.revision.load(Ordering::Acquire) == revision {
                return measurement;
            }
        }
    }
}
