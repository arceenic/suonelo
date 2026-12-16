use super::seek::{seek_cmd, step_cmd};
use super::session::{OpenTarget, SourceOrigin};
use super::{
    Active, advance_generation, clear_active, open_and_set, set_error, set_idle, set_output_cmd,
    track_identity, update_checkpoint,
};
use crate::player::dto::{
    LocalTrackEntry, PlayerEvent, PlayerPlaybackState, PlayerSnapshot, PresentationClockDto,
};
use crate::player::{Cmd, Shared, emit_event};
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) fn handle_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    cmd: Cmd,
    last_tick: &mut Instant,
) {
    if shared.suspended.load(Ordering::Acquire)
        && !matches!(cmd, Cmd::Suspend { .. } | Cmd::Stop { .. })
    {
        match cmd {
            Cmd::Load { reply, .. }
            | Cmd::TogglePause { reply }
            | Cmd::Seek { reply, .. }
            | Cmd::Step { reply, .. }
            | Cmd::SetOutput { reply, .. } => reply_snapshot(shared, reply),
            _ => {}
        }
        return;
    }
    match cmd {
        Cmd::Suspend { reply } => {
            super::sleep::suspend(shared, owner, active);
            reply_snapshot(shared, reply);
        }
        Cmd::Shutdown => {}
        Cmd::Load {
            queue,
            index,
            device,
            bit_perfect,
            reply,
        } => {
            load_cmd(shared, owner, active, queue, index, device, bit_perfect);
            reply_snapshot(shared, reply);
        }
        Cmd::TogglePause { reply } => {
            toggle_pause_cmd(shared, owner, active, last_tick);
            reply_snapshot(shared, reply);
        }
        Cmd::Seek { position_ms, reply } => {
            seek_cmd(shared, owner, active, position_ms);
            reply_snapshot(shared, reply);
        }
        Cmd::Step { delta, reply } => {
            step_cmd(shared, owner, active, delta);
            reply_snapshot(shared, reply);
        }
        Cmd::Stop { reply } => {
            clear_active(shared, active);
            set_idle(shared);
            reply_snapshot(shared, reply);
        }
        Cmd::SetOutput {
            device,
            bit_perfect,
            reply,
        } => {
            set_output_cmd(shared, owner, active, device, bit_perfect);
            reply_snapshot(shared, reply);
        }
    }
}

fn load_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    queue: Vec<LocalTrackEntry>,
    index: usize,
    device: Option<String>,
    bit_perfect: bool,
) {
    shared.queue_revision.fetch_add(1, Ordering::Release);
    clear_active(shared, active);
    let loading = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.generation = advance_generation(shared);
        g.clock = PresentationClockDto::default();
        g.state = PlayerPlaybackState::Loading;
        g.queue = queue.clone();
        g.index = index;
        g.track = queue.get(index).map(track_identity);
        g.position_ms = 0;
        g.duration_ms = 0;
        g.device = device.clone();
        g.bit_perfect_requested = bit_perfect;
        g.error = None;
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(loading)));
    if let Some(track) = queue.get(index) {
        open_and_set(
            shared,
            owner,
            active,
            OpenTarget::fresh(track, index, device, bit_perfect),
        );
    } else {
        set_error(shared, "Track index out of range.".into());
    }
}

pub(super) fn reply_snapshot(shared: &Shared, reply: std::sync::mpsc::SyncSender<PlayerSnapshot>) {
    let snap = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .clone();
    let _ = reply.send(snap);
}

fn pause_playing(shared: &Shared, active: &mut Option<Active>) {
    shared.desired_playing.store(false, Ordering::Release);
    if let Some(cur) = active.as_mut()
        && cur.prepared.is_none()
    {
        cur.preparation_attempted = false;
    }
    update_checkpoint(shared, active.as_mut());
    let pause_error = active
        .as_mut()
        .and_then(|cur| cur.opened.sink.pause().err());
    update_checkpoint(shared, active.as_mut());
    if pause_error.is_some() {
        clear_active(shared, active);
    }
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.state = PlayerPlaybackState::Paused;
        if let Some(error) = pause_error {
            g.error = Some(format!(
                "Output released while paused. Press Play to reopen it. {error}"
            ));
            g.signal_path.fallback_reason = g.error.clone();
        }
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

fn resume_or_reopen(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    last_tick: &mut Instant,
) {
    if let Some(cur) = active.as_mut() {
        if let Err(err) = cur.opened.sink.resume() {
            set_error(shared, err);
            clear_active(shared, active);
            return;
        }
        owner.decoder.run(true);
        shared.desired_playing.store(true, Ordering::Release);
        let snap = {
            let mut g = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.state = PlayerPlaybackState::Playing;
            g.error = None;
            g.publish()
        };
        *last_tick = Instant::now();
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
        return;
    }
    let (q, idx, dev, bp, checkpoint) = {
        let g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (
            g.queue.clone(),
            g.index,
            g.device.clone(),
            g.bit_perfect_requested,
            g.checkpoint(),
        )
    };
    if let Some(track) = q.get(idx) {
        open_and_set(
            shared,
            owner,
            active,
            OpenTarget {
                track,
                index: idx,
                device: dev,
                bit_perfect: bp,
                origin: SourceOrigin::checkpoint(&checkpoint),
                playing: true,
            },
        );
    }
}

pub(super) fn toggle_pause_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    last_tick: &mut Instant,
) {
    let cur_state = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .state;
    if cur_state == PlayerPlaybackState::Playing {
        pause_playing(shared, active);
    } else if cur_state == PlayerPlaybackState::Loading && active.is_none() {
        shared.desired_playing.store(false, Ordering::Release);
        let snap = {
            let mut g = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.state = PlayerPlaybackState::Paused;
            g.publish()
        };
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    } else {
        resume_or_reopen(shared, owner, active, last_tick);
    }
}
