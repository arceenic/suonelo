use super::SinkMeasurement;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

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
        let seq = self.revision.load(Ordering::Relaxed);
        self.revision.store(seq.wrapping_add(1), Ordering::Relaxed);
        // Order the odd-sequence store before payload updates on weakly-ordered CPUs (ARM64).
        fence(Ordering::Release);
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
        self.revision.store(seq.wrapping_add(2), Ordering::Release);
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
            // Ensure all relaxed payload loads finish before reading the closing sequence.
            fence(Ordering::Acquire);
            if self.revision.load(Ordering::Relaxed) == revision {
                return measurement;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Measurements, SinkMeasurement};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn seqlock_prevents_torn_reads_and_preserves_monotonicity_under_contention() {
        const ITERATIONS: u64 = 150_000;
        let measurements = Arc::new(Measurements::new());
        let done = Arc::new(AtomicBool::new(false));

        let mut readers = Vec::new();
        for _ in 0..2 {
            let m = measurements.clone();
            let flag = done.clone();
            readers.push(std::thread::spawn(move || {
                let mut prev = 0_u64;
                while !flag.load(Ordering::Acquire) {
                    let snap = m.read();
                    assert!(
                        snap.submitted_frames >= prev,
                        "non-monotonic submitted frames: {} < {prev}",
                        snap.submitted_frames
                    );
                    prev = snap.submitted_frames;
                    if prev > 0 {
                        assert_eq!(snap.downstream_queue_frames, Some(prev * 2));
                        assert_eq!(snap.device_position_frames, Some(prev * 3));
                        assert_eq!(snap.period_frames, (prev % 4096) as u32);
                        assert_eq!(snap.converter_delay_frames, prev * 5);
                        assert_eq!(snap.underruns, prev / 7);
                    }
                }
            }));
        }

        for n in 1..=ITERATIONS {
            measurements.publish(SinkMeasurement {
                submitted_frames: n,
                downstream_queue_frames: Some(n * 2),
                device_position_frames: Some(n * 3),
                period_frames: (n % 4096) as u32,
                converter_delay_frames: n * 5,
                converter_lookahead_frames: n * 7,
                converter_block_frames: (n % 1024) as u32,
                underruns: n / 7,
                low_watermark_frames: 480,
                high_watermark_frames: 960,
            });
        }
        done.store(true, Ordering::Release);
        for r in readers {
            r.join().expect("seqlock reader");
        }
        let final_snap = measurements.read();
        assert_eq!(final_snap.submitted_frames, ITERATIONS);
        assert_eq!(final_snap.downstream_queue_frames, Some(ITERATIONS * 2));
    }
}
