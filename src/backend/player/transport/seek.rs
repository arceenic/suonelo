use super::session::{OpenNoticePolicy, OpenTarget, SourceOrigin};
use super::topology::TopologyState;
use super::{
    Active, advance_generation, clear_active, open_and_set, prime_at, set_error, set_idle,
    track_identity,
};
use crate::player::dto::{PlayerEvent, PlayerPlaybackState, PresentationClockDto};
use crate::player::{Shared, emit_event};
use std::sync::atomic::Ordering;

fn seek_active(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    position_ms: u64,
    was_playing: bool,
    epoch: u64,
) {
    let Some(cur) = active.as_mut() else {
        return;
    };
    let rate = cur.dec.sample_rate();
    let requested =
        ((u128::from(position_ms) * u128::from(rate)) / 1_000).min(u128::from(u64::MAX)) as u64;
    let sample = cur
        .dec
        .total
        .map_or(requested, |total| requested.min(total));
    let clamped = super::sample_to_ms(sample, rate);
    let result = prime_at(shared, owner, cur, sample).and_then(|()| {
        if was_playing {
            owner.decoder.run(true);
            cur.opened.sink.resume()
        } else {
            Ok(())
        }
    });
    if let Err(err) = result {
        clear_active(shared, active);
        if shared.command_sequence.load(Ordering::Acquire) == epoch {
            set_error(shared, err);
        }
        return;
    }
    shared.position_ms.store(clamped, Ordering::Relaxed);
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.position_ms = clamped;
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

pub(super) fn seek_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    position_ms: u64,
) {
    let (was_playing, epoch, track, index, device, bit_perfect) = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.generation = advance_generation(shared);
        g.clock = PresentationClockDto::default();
        (
            shared.desired_playing.load(Ordering::Acquire),
            g.command_id,
            g.queue.get(g.index).cloned(),
            g.index,
            g.device.clone(),
            g.bit_perfect_requested,
        )
    };
    if shared.command_sequence.load(Ordering::Acquire) != epoch {
        return;
    }
    if active.is_none()
        && was_playing
        && let Some(track) = track
    {
        open_and_set(
            shared,
            owner,
            active,
            topo,
            OpenTarget {
                track: &track,
                index,
                device,
                bit_perfect,
                origin: SourceOrigin::Milliseconds(position_ms),
                playing: true,
                is_fresh_start: false,
            },
            OpenNoticePolicy::Standard,
        );
    } else if active.is_some() {
        seek_active(shared, owner, active, position_ms, was_playing, epoch);
    } else {
        let snap = {
            let mut snapshot = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            snapshot.position_ms = position_ms;
            if snapshot.track.is_some() {
                snapshot.state = PlayerPlaybackState::Paused;
            }
            shared
                .position_ms
                .store(snapshot.position_ms, Ordering::Relaxed);
            snapshot.publish()
        };
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    }
}

pub(super) fn step_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    delta: isize,
) {
    let (q, cur_idx, dev, bp) = {
        let g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (
            g.queue.clone(),
            g.index,
            g.device.clone(),
            g.bit_perfect_requested,
        )
    };
    let next_idx = cur_idx.checked_add_signed(delta);
    if let Some(idx) = next_idx
        && let Some(track) = q.get(idx)
    {
        clear_active(shared, active);
        {
            let mut g = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.generation = advance_generation(shared);
            g.index = idx;
            g.track = Some(track_identity(track));
            g.position_ms = 0;
            g.duration_ms = 0;
            g.clock = PresentationClockDto::default();
            g.state = PlayerPlaybackState::Loading;
        }
        open_and_set(
            shared,
            owner,
            active,
            topo,
            OpenTarget::fresh(track, idx, dev, bp),
            OpenNoticePolicy::Standard,
        );
    } else if delta > 0 {
        clear_active(shared, active);
        set_idle(shared);
    }
}
