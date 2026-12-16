use super::PlayerDecoder;
use crate::player::Shared;
use crate::player::dto::{LocalTrackEntry, PlayerTrackIdentity};
use crate::player::output::OutputRequest;
use std::sync::atomic::Ordering;

pub(super) fn format_key(dec: &PlayerDecoder, is_preview: bool) -> (u32, u16, u8, bool, bool) {
    (
        dec.sample_rate(),
        dec.channels(),
        dec.bits_per_sample(),
        dec.is_lossless(),
        is_preview,
    )
}

pub(super) fn req_for_decoder(
    dec: &PlayerDecoder,
    device_id: Option<String>,
    bit_perfect: bool,
    is_preview: bool,
) -> OutputRequest {
    OutputRequest {
        device_id,
        bit_perfect,
        sample_rate: dec.sample_rate(),
        channels: dec.channels(),
        bits_per_sample: dec.bits_per_sample(),
        is_lossless: dec.is_lossless(),
        is_preview,
    }
}

pub(super) fn track_duration_ms(dec: &PlayerDecoder, track: &LocalTrackEntry) -> u64 {
    let total = dec.duration_samples;
    if total > 0 && dec.sample_rate() > 0 {
        sample_to_ms(total, dec.sample_rate())
    } else {
        u64::from(track.duration_secs) * 1_000
    }
}

pub(super) fn track_identity(track: &LocalTrackEntry) -> PlayerTrackIdentity {
    PlayerTrackIdentity {
        job_id: track.job_id,
        file_id: track.file_id,
    }
}

pub(super) fn sample_to_ms(sample: u64, rate: u32) -> u64 {
    if rate == 0 {
        0
    } else {
        ((u128::from(sample) * 1_000) / u128::from(rate)).min(u128::from(u64::MAX)) as u64
    }
}

pub(super) fn advance_generation(shared: &Shared) -> u64 {
    shared.generation_sequence.fetch_add(1, Ordering::Relaxed) + 1
}
