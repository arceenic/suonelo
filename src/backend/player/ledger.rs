use super::dto::{ClockQuality, PlayerTrackIdentity, PresentationClockDto, SignalPathDto};
use super::output::SinkMeasurement;
use std::collections::VecDeque;

pub(super) struct Segment {
    pub marker: u64,
    pub origin: u64,
    pub rate: u32,
    pub total: Option<u64>,
    pub index: usize,
    pub duration_ms: u64,
    pub generation: u64,
    pub track: PlayerTrackIdentity,
    pub signal_path: SignalPathDto,
}

/// Markers are positions in submitted content, never wall time or decoder progress.
/// Synthetic silence is absent from this ledger and cannot advance a source frame.
pub(super) struct PresentationLedger {
    segments: VecDeque<Segment>,
}

impl PresentationLedger {
    pub fn new(segment: Segment) -> Self {
        let mut segments = VecDeque::with_capacity(4);
        segments.push_back(segment);
        Self { segments }
    }
    pub fn append(&mut self, segment: Segment) {
        self.segments.push_back(segment);
    }
    pub fn latest(&self) -> &Segment {
        self.segments.back().expect("active content segment")
    }

    pub fn project(
        &self,
        measurement: SinkMeasurement,
        device_rate: u32,
    ) -> (&Segment, PresentationClockDto) {
        let presented = measurement.downstream_queue_frames.map(|queue| {
            measurement
                .submitted_frames
                .saturating_sub(queue)
                .saturating_sub(measurement.converter_delay_frames)
        });
        let segment = presented
            .and_then(|frame| self.segments.iter().rev().find(|s| frame >= s.marker))
            .unwrap_or_else(|| self.segments.front().expect("active content segment"));
        let source = presented.map(|frame| {
            let delta = ((u128::from(frame.saturating_sub(segment.marker))
                * u128::from(segment.rate))
                / u128::from(device_rate.max(1)))
            .min(u128::from(u64::MAX)) as u64;
            let position = segment.origin.saturating_add(delta);
            segment.total.map_or(position, |total| position.min(total))
        });
        (
            segment,
            PresentationClockDto {
                quality: if presented.is_some() {
                    ClockQuality::RenderedMinusQueue
                } else {
                    ClockQuality::Unknown
                },
                source_frame: source,
                source_sample_rate: Some(segment.rate),
                submitted_frames: Some(measurement.submitted_frames),
                rendered_frames: presented,
                downstream_queue_frames: measurement.downstream_queue_frames,
                converter_delay_frames: Some(measurement.converter_delay_frames),
            },
        )
    }

    pub fn retire_before(&mut self, generation: u64) {
        while self.segments.len() > 1
            && self
                .segments
                .front()
                .is_some_and(|s| s.generation < generation)
        {
            self.segments.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PresentationLedger, Segment};
    use crate::player::dto::{PlayerTrackIdentity, SignalPathDto};
    use crate::player::output::SinkMeasurement;

    fn segment(marker: u64, generation: u64) -> Segment {
        Segment {
            marker,
            origin: 0,
            rate: 48_000,
            total: Some(48_000),
            index: generation as usize,
            duration_ms: 1_000,
            generation,
            track: PlayerTrackIdentity {
                job_id: 1,
                file_id: generation,
            },
            signal_path: SignalPathDto::default(),
        }
    }

    #[test]
    fn track_switch_waits_for_presentation_marker_and_underrun_silence_is_absent() {
        let mut ledger = PresentationLedger::new(segment(0, 1));
        ledger.append(segment(48_000, 2));
        let mut measurement = SinkMeasurement {
            submitted_frames: 48_100,
            downstream_queue_frames: Some(200),
            ..Default::default()
        };
        let (track, clock) = ledger.project(measurement, 48_000);
        assert_eq!((track.generation, clock.source_frame), (1, Some(47_900)));
        measurement.downstream_queue_frames = Some(100);
        let (track, clock) = ledger.project(measurement, 48_000);
        assert_eq!((track.generation, clock.source_frame), (2, Some(0)));
        measurement.downstream_queue_frames = Some(0);
        let (_, before) = ledger.project(measurement, 48_000);
        measurement.device_position_frames = Some(200_000); // device rendered silence while producer stalled
        assert_eq!(
            ledger.project(measurement, 48_000).1.source_frame,
            before.source_frame
        );
    }

    #[test]
    fn conversion_delay_and_seek_origin_map_to_source_frames() {
        let mut source = segment(0, 1);
        source.origin = 12_000;
        source.rate = 44_100;
        let ledger = PresentationLedger::new(source);
        let measurement = SinkMeasurement {
            submitted_frames: 960,
            downstream_queue_frames: Some(240),
            converter_delay_frames: 240,
            ..Default::default()
        };
        assert_eq!(
            ledger.project(measurement, 48_000).1.source_frame,
            Some(12_441)
        );
    }

    #[test]
    fn converted_partial_write_boundary_uses_device_frames_and_ignores_silence() {
        let mut first = segment(0, 1);
        first.rate = 44_100;
        first.total = Some(44_100);
        let mut next = segment(48_000, 2);
        next.rate = 44_100;
        next.total = Some(44_100);
        let mut ledger = PresentationLedger::new(first);
        ledger.append(next);
        // A44100-frame source track maps to48000device frames. The next partial
        // acceptance contributes108device frames from100source frames.
        let mut measurement = SinkMeasurement {
            submitted_frames: 48_108,
            downstream_queue_frames: Some(200),
            ..Default::default()
        };
        let (track, clock) = ledger.project(measurement, 48_000);
        assert_eq!(track.generation, 1);
        assert_eq!(clock.source_frame, Some(47_908 * 44_100 / 48_000));
        measurement.downstream_queue_frames = Some(108);
        let (track, clock) = ledger.project(measurement, 48_000);
        assert_eq!((track.generation, clock.source_frame), (2, Some(0)));
        measurement.downstream_queue_frames = Some(0);
        let before = ledger.project(measurement, 48_000).1;
        assert_eq!(before.source_frame, Some(99));
        measurement.device_position_frames = Some(9_000_000); // zero acceptance / synthetic silence
        assert_eq!(ledger.project(measurement, 48_000).1, before);
    }
}
