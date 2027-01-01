use super::{Active, PlayerDecoder, advance_generation, sample_to_ms, track_identity};
use crate::player::blocks::{BlockHeader, NegotiatedPcm, TransportToken};
use crate::player::dto::{
    PlayerEvent, PlayerPlaybackState, PlayerSnapshot, PlayerTrackIdentity, PresentationClockDto,
    SignalPathDto,
};
use crate::player::ledger::{PresentationLedger, Segment};
use crate::player::output::load_volume;
use crate::player::output::owner::AcceptedOutput;
use crate::player::{Shared, emit_event};
use std::sync::atomic::Ordering;

pub(super) fn clear_active(shared: &Shared, active: &mut Option<Active>) {
    if let Err(error) = release_active(shared, active) {
        let mut snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        snapshot.error = Some(format!("Output release failed: {error}"));
    }
}

/// Wait for interrupted native writes and publish their final measurement before
/// capturing an origin or advancing the transport generation.
pub(super) fn quiesce_active(
    shared: &Shared,
    owner: &super::Owners,
    active: Option<&Active>,
) -> Result<(), String> {
    let epoch = shared.command_sequence.load(Ordering::Acquire);
    let decoder_error = owner.decoder.pause(epoch).err();
    let output_error = active.and_then(|cur| cur.opened.sink.pause().err());
    decoder_error.or(output_error).map_or(Ok(()), Err)
}

/// Checkpoint and release is used by stop/shutdown, output replacement and recovery.
/// Sleep admission can call this same operation and retain the resulting checkpoint.
pub(super) fn release_active(shared: &Shared, active: &mut Option<Active>) -> Result<(), String> {
    update_checkpoint(shared, active.as_mut());
    *shared
        .live_volume
        .lock()
        .expect("player live volume mutex poisoned") = None;
    shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .signal_path = SignalPathDto::default();
    if let Some(cur) = active.take() {
        cur.opened.sink.close()?;
    }
    Ok(())
}

pub(super) fn install_live_volume(shared: &Shared, opened: &AcceptedOutput) {
    let session = opened.signal_path.session.as_ref();
    let binding = crate::player::ActiveGain {
        session_id: session.map(|s| s.id),
        unity_gain: session.is_some_and(|s| s.unity_gain),
        hardware_volume_control: session.is_some_and(|s| s.hardware_volume_control),
        control: opened.volume_control.clone(),
    };
    let next_ui_volume = {
        let mut live = shared
            .live_volume
            .lock()
            .expect("player live volume mutex poisoned");
        let ui_volume = if binding.hardware_volume_control {
            // Never overwrite or spike DAC hardware volume on open; reflect the DAC's current level.
            opened.initial_volume.map(|v| v.clamp(0.0, 1.0))
        } else {
            let software_vol = load_volume(&shared.volume_bits);
            if let Some(apply) = &binding.control {
                apply(if binding.unity_gain {
                    1.0
                } else {
                    software_vol
                });
            }
            (!binding.unity_gain).then_some(software_vol)
        };
        *live = Some(binding);
        ui_volume
    };
    if let Some(vol) = next_ui_volume {
        shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .volume = vol;
    }
}

pub(super) fn update_checkpoint(shared: &Shared, active: Option<&mut Active>) {
    let Some(cur) = active else {
        return;
    };
    let measurement = cur.opened.sink.measurement();
    if measurement.underruns > cur.last_logged_underruns {
        let delta = measurement.underruns - cur.last_logged_underruns;
        cur.last_logged_underruns = measurement.underruns;
        super::log::log_underrun(&shared.debug_log, delta, measurement.underruns);
    }
    let device_rate = cur
        .opened
        .signal_path
        .session
        .as_ref()
        .and_then(|s| s.accepted_format.as_ref())
        .map_or(cur.dec.sample_rate(), |f| f.sample_rate);
    let (segment, clock) = cur.ledger.project(measurement, device_rate);
    let (changed, gapless_log) = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        if g.generation > segment.generation {
            return;
        }
        let prev_track = g.track;
        let changed = g.generation != segment.generation || prev_track != Some(segment.track);
        let gapless_track = (changed && prev_track.is_some() && prev_track != Some(segment.track))
            .then(|| {
                (
                    g.queue.get(segment.index).cloned(),
                    g.device_name.clone(),
                    segment.signal_path.clone(),
                )
            });
        if changed {
            g.generation = segment.generation;
            g.track = Some(segment.track);
            g.index = segment.index;
            g.duration_ms = segment.duration_ms;
            g.signal_path = segment.signal_path.clone();
        }
        g.clock = clock;
        if let Some(frame) = clock.source_frame {
            g.position_ms = sample_to_ms(frame, segment.rate);
            g.remember_origin(frame, segment.rate);
        }
        shared.position_ms.store(g.position_ms, Ordering::Relaxed);
        (changed.then(|| g.publish()), gapless_track)
    };
    let generation = segment.generation;
    cur.ledger.retire_before(generation);
    if let Some((Some(track), dev_name, signal_path)) = gapless_log {
        super::log::log_track_started(
            &shared.debug_log,
            &track,
            &signal_path,
            dev_name.as_deref(),
            true,
        );
    }
    if let Some(snapshot) = changed {
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snapshot)));
    }
}

pub(super) fn segment_for(
    shared: &Shared,
    dec: &PlayerDecoder,
    opened: &AcceptedOutput,
    origin: u64,
) -> Segment {
    let g = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned");
    Segment {
        marker: 0,
        origin,
        rate: dec.sample_rate(),
        total: dec.total_samples(),
        index: g.index,
        duration_ms: g.duration_ms,
        generation: g.generation,
        track: g.track.expect("active track"),
        signal_path: opened.signal_path.clone(),
    }
}

pub(super) fn block_header(
    shared: &Shared,
    dec: &PlayerDecoder,
    opened: &AcceptedOutput,
    origin: u64,
) -> BlockHeader {
    let g = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned");
    BlockHeader {
        token: TransportToken {
            command_id: g.command_id,
            generation: g.generation,
            track: g.track.unwrap_or(PlayerTrackIdentity {
                job_id: 0,
                file_id: 0,
            }),
        },
        session_id: opened.signal_path.session.as_ref().map_or(0, |s| s.id),
        source_frame_origin: origin,
        source_frames: 0,
        source_rate: dec.rate,
        output_format: opened
            .signal_path
            .session
            .as_ref()
            .and_then(|s| s.accepted_format.as_ref())
            .map(NegotiatedPcm::from),
        channels: dec.channels(),
        valid_bits: dec.bits_per_sample(),
        representation: if dec.lossless {
            crate::player::dto::PcmRepresentation::SignedInteger
        } else {
            crate::player::dto::PcmRepresentation::Float
        },
    }
}

pub(super) fn set_output_issue(shared: &Shared, err: String) {
    shared.desired_playing.store(false, Ordering::Release);
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.state = PlayerPlaybackState::Paused;
        g.signal_path = SignalPathDto::default();
        g.error = Some(format!(
            "Output unavailable. Choose an available output, then press Play. {err}"
        ));
        g.signal_path.fallback_reason = g.error.clone();
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

pub(super) fn begin_loading(shared: &Shared, index: usize, duration_ms: u64) -> u64 {
    let mut snapshot = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned");
    let track = snapshot.queue.get(index).map(track_identity);
    let changed = snapshot.index != index || snapshot.track != track;
    if changed || snapshot.state != PlayerPlaybackState::Loading {
        snapshot.generation = advance_generation(shared);
    }
    if changed {
        snapshot.position_ms = 0;
        snapshot.clock = PresentationClockDto::default();
    }
    snapshot.index = index;
    snapshot.track = track;
    snapshot.duration_ms = duration_ms;
    snapshot.state = PlayerPlaybackState::Loading;
    snapshot.signal_path = SignalPathDto::default();
    snapshot.error = None;
    snapshot.generation
}

pub(super) fn commit_opened(
    shared: &Shared,
    cur: &Active,
    state: PlayerPlaybackState,
    pinned_absent: Option<bool>,
) -> PlayerSnapshot {
    let segment = cur.ledger.latest();
    let rate = cur.dec.rate;
    let position_ms = sample_to_ms(segment.origin, rate);
    shared.position_ms.store(position_ms, Ordering::Relaxed);
    let mut snapshot = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned");
    snapshot.state = state;
    snapshot.index = segment.index;
    snapshot.track = snapshot.queue.get(segment.index).map(track_identity);
    snapshot.position_ms = position_ms;
    snapshot.duration_ms = cur.duration_ms;
    snapshot.signal_path = cur.opened.signal_path.clone();
    snapshot.clock = PresentationClockDto {
        source_frame: Some(segment.origin),
        source_sample_rate: Some(rate),
        ..Default::default()
    };
    if let Some(absent) = pinned_absent {
        snapshot.pinned_device_absent = absent;
    }
    snapshot.remember_origin(segment.origin, rate);
    snapshot.error = None;
    snapshot.publish()
}

pub(super) fn set_idle(shared: &Shared) {
    shared.desired_playing.store(false, Ordering::Release);
    shared.position_ms.store(0, Ordering::Relaxed);
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.generation = advance_generation(shared);
        g.state = PlayerPlaybackState::Idle;
        g.track = None;
        g.position_ms = 0;
        g.pinned_device_reconnecting = false;
        g.signal_path = SignalPathDto::default();
        g.clock = PresentationClockDto::default();
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

pub(super) fn set_error(shared: &Shared, err: String) {
    shared.desired_playing.store(false, Ordering::Release);
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.state = PlayerPlaybackState::Error;
        g.signal_path = SignalPathDto::default();
        g.clock = PresentationClockDto::default();
        g.error = Some(err);
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

pub(super) fn primed_active(
    dec: PlayerDecoder,
    opened: AcceptedOutput,
    frame: u64,
    index: usize,
    duration_ms: u64,
    generation: u64,
    track: &crate::player::dto::LocalTrackEntry,
) -> Active {
    let ledger = PresentationLedger::new(Segment {
        marker: 0,
        origin: frame,
        rate: dec.rate,
        total: dec.total,
        index,
        duration_ms,
        generation,
        track: track_identity(track),
        signal_path: opened.signal_path.clone(),
    });
    Active {
        format_key: super::format_key(&dec, track.is_preview),
        dec,
        opened,
        duration_ms,
        ledger,
        prepared: None,
        track_start: 0,
        last_logged_underruns: 0,
        preparation_attempted: false,
        prepare_error: None,
    }
}
