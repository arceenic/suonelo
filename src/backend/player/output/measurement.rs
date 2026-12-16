#[derive(Clone, Copy, Default)]
struct ContentSpan {
    start: u64,
    frames: u64,
}

/// Bounded render timeline. Device time may include underrun/EOF silence; only
/// recorded content intervals advance the listener's position.
pub(super) struct ContentTimeline {
    spans: Vec<ContentSpan>,
    head: usize,
    length: usize,
    completed: u64,
}

impl ContentTimeline {
    pub fn new(capacity: usize) -> Self {
        Self {
            spans: vec![ContentSpan::default(); capacity.max(1)],
            head: 0,
            length: 0,
            completed: 0,
        }
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.length = 0;
        self.completed = 0;
    }

    pub fn presented(&self, position: u64) -> u64 {
        (0..self.length).fold(self.completed, |acc, n| {
            let span = self.spans[(self.head + n) % self.spans.len()];
            acc.saturating_add(position.saturating_sub(span.start).min(span.frames))
        })
    }

    pub fn submit(&mut self, position: u64, start: u64, frames: u64) -> bool {
        while self.length > 0 {
            let span = self.spans[self.head];
            if span.start.saturating_add(span.frames) > position {
                break;
            }
            self.completed = self.completed.saturating_add(span.frames);
            self.head = (self.head + 1) % self.spans.len();
            self.length -= 1;
        }
        if frames == 0 {
            return true;
        }
        if self.length == self.spans.len() {
            return false;
        }
        let index = (self.head + self.length) % self.spans.len();
        self.spans[index] = ContentSpan { start, frames };
        self.length += 1;
        true
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SinkMeasurement {
    pub submitted_frames: u64,
    pub downstream_queue_frames: Option<u64>,
    pub device_position_frames: Option<u64>,
    pub period_frames: u32,
    pub converter_delay_frames: u64,
    pub converter_lookahead_frames: u64,
    pub converter_block_frames: u32,
    pub underruns: u64,
    pub low_watermark_frames: u32,
    pub high_watermark_frames: u32,
}

#[cfg(test)]
mod tests {
    use super::ContentTimeline;

    #[test]
    fn device_silence_never_advances_content_and_bounded_intervals_retire() {
        let mut ledger = ContentTimeline::new(2);
        assert!(ledger.submit(0, 0, 10));
        assert!(ledger.submit(20, 30, 5));
        assert_eq!(ledger.presented(25), 10);
        assert_eq!(ledger.presented(33), 13);
        assert_eq!(ledger.presented(1000), 15);
        assert!(ledger.submit(1000, 1010, 7));
        assert_eq!(ledger.presented(1017), 22);
        ledger.reset();
        assert_eq!(ledger.presented(2000), 0);
    }

    #[test]
    fn saturating_timeline_math_prevents_u64_overflow() {
        let mut ledger = ContentTimeline::new(2);
        assert!(ledger.submit(0, 0, u64::MAX - 4));
        assert!(ledger.submit(u64::MAX - 1, u64::MAX - 10, 10));
        assert_eq!(ledger.presented(u64::MAX), u64::MAX);
    }
}
