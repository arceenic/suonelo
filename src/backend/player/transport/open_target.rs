use super::PlayerDecoder;
use crate::player::dto::{LocalTrackEntry, PlayerCheckpoint};

#[derive(Clone, Copy)]
pub(super) enum SourceOrigin {
    Frame(u64),
    Milliseconds(u64),
}
impl SourceOrigin {
    pub fn checkpoint(checkpoint: &PlayerCheckpoint) -> Self {
        checkpoint
            .clock
            .source_frame
            .map_or(Self::Milliseconds(checkpoint.position_ms), Self::Frame)
    }
    pub fn resolve(self, source: &PlayerDecoder) -> u64 {
        let frame = match self {
            Self::Frame(frame) => frame,
            Self::Milliseconds(ms) => ms.saturating_mul(u64::from(source.rate)) / 1000,
        };
        source.total.map_or(frame, |total| frame.min(total))
    }
}

pub(super) struct OpenTarget<'a> {
    pub track: &'a LocalTrackEntry,
    pub index: usize,
    pub device: Option<String>,
    pub bit_perfect: bool,
    pub origin: SourceOrigin,
    pub playing: bool,
}
impl<'a> OpenTarget<'a> {
    pub fn fresh(
        track: &'a LocalTrackEntry,
        index: usize,
        device: Option<String>,
        bit_perfect: bool,
    ) -> Self {
        Self {
            track,
            index,
            device,
            bit_perfect,
            origin: SourceOrigin::Frame(0),
            playing: true,
        }
    }
}
