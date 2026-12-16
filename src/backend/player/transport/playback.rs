use super::session::OpenTarget;
use super::{
    Active, Prepared, advance_generation, clear_active, format_key, open_and_set, req_for_decoder,
    set_error, set_idle, track_duration_ms, track_identity, update_checkpoint,
};
use crate::player::blocks::TransportToken;
use crate::player::dto::{PlayerEvent, PlayerTick};
use crate::player::ledger::Segment;
use crate::player::output::source_format;
use crate::player::{Shared, emit_event};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) fn step_audio(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    last_tick: &mut Instant,
) {
    if let Some(error) = owner.decoder.error() {
        clear_active(shared, active);
        set_error(shared, error);
        return;
    }
    if let Some(error) = active.as_ref().and_then(|cur| cur.opened.sink.error()) {
        recover(shared, owner, active, error);
        return;
    }
    let Some(cur) = active.as_mut() else {
        return;
    };
    let decoded = owner
        .decoder
        .progress
        .produced
        .load(Ordering::Acquire)
        .saturating_sub(cur.track_start);
    if !cur.preparation_attempted
        && cur
            .dec
            .total
            .is_none_or(|total| total.saturating_sub(decoded) < u64::from(cur.dec.rate) / 2)
    {
        prepare_next(shared, owner, cur);
    }
    if owner.decoder.progress.eof.load(Ordering::Acquire) {
        finish_or_advance(shared, owner, active);
        return;
    }
    if last_tick.elapsed() >= Duration::from_millis(60) {
        update_checkpoint(shared, Some(cur));
        let tick = {
            let snapshot = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            PlayerTick {
                command_id: snapshot.command_id,
                generation: snapshot.generation,
                track: snapshot.track,
                clock: snapshot.clock,
                position_ms: snapshot.position_ms,
            }
        };
        emit_event(shared, PlayerEvent::Tick(tick));
        *last_tick = Instant::now();
    }
}

fn prepare_next(shared: &Shared, owner: &super::Owners, cur: &mut Active) {
    cur.preparation_attempted = true;
    let (track, index, epoch, revision) = {
        let snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let index = cur.ledger.latest().index + 1;
        (
            snapshot.queue.get(index).cloned(),
            index,
            snapshot.command_id,
            shared.queue_revision.load(Ordering::Acquire),
        )
    };
    let Some(track) = track else {
        return;
    };
    match owner.decoder.prepare(Path::new(&track.path), epoch) {
        Ok(info) if shared.queue_revision.load(Ordering::Acquire) == revision => {
            cur.prepared = Some(Prepared {
                compatible: cur.format_key == format_key(&info, track.is_preview),
                info,
                index,
                identity: track_identity(&track),
                queue_revision: revision,
            });
        }
        Ok(_) => {}
        Err(error) if shared.command_sequence.load(Ordering::Acquire) == epoch => {
            cur.prepare_error = Some(error)
        }
        Err(_) => {}
    }
}

fn advance_to_prepared(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    prepared: Prepared,
) {
    let Some(cur) = active.as_mut() else {
        return;
    };
    let (track, device, bit_perfect, epoch) = {
        let snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (
            snapshot.queue.get(prepared.index).cloned(),
            snapshot.device.clone(),
            snapshot.bit_perfect_requested,
            snapshot.command_id,
        )
    };
    let Some(track) = track.filter(|track| track_identity(track) == prepared.identity) else {
        return;
    };
    if prepared.queue_revision != shared.queue_revision.load(Ordering::Acquire) {
        return;
    }
    if prepared.compatible {
        if let Err(error) = install_compatible(shared, owner, cur, prepared, &track) {
            clear_active(shared, active);
            set_error(shared, error);
        }
        return;
    }
    if let Err(error) = cur.opened.sink.drain() {
        clear_active(shared, active);
        set_error(shared, error);
        return;
    }
    if shared.command_sequence.load(Ordering::Acquire) != epoch {
        return;
    }
    clear_active(shared, active);
    open_and_set(
        shared,
        owner,
        active,
        OpenTarget::fresh(&track, prepared.index, device, bit_perfect),
    );
}

fn finish_or_advance(shared: &Shared, owner: &super::Owners, active: &mut Option<Active>) {
    let Some(cur) = active.as_mut() else {
        return;
    };
    if !cur.preparation_attempted {
        prepare_next(shared, owner, cur);
    }
    if let Some(error) = cur.prepare_error.take() {
        clear_active(shared, active);
        set_error(shared, error);
        return;
    }
    if let Some(prepared) = cur.prepared.take() {
        advance_to_prepared(shared, owner, active, prepared);
        return;
    }
    let result = cur.opened.sink.drain();
    if shared.control.cancelled.load(Ordering::Acquire) {
        return;
    }
    clear_active(shared, active);
    match result {
        Ok(()) => set_idle(shared),
        Err(error) => set_error(shared, error),
    }
}

fn recover(shared: &Shared, owner: &super::Owners, active: &mut Option<Active>, error: String) {
    update_checkpoint(shared, active.as_mut());
    let Some(cur) = active.as_mut() else {
        return;
    };
    if cur.recovery_attempted {
        clear_active(shared, active);
        super::set_output_issue(shared, error);
        return;
    }
    cur.recovery_attempted = true;
    let (device, bit_perfect) = {
        let snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (snapshot.device.clone(), snapshot.bit_perfect_requested)
    };
    super::set_output_cmd(shared, owner, active, device, bit_perfect);
    if let Some(cur) = active.as_mut() {
        cur.recovery_attempted = true;
    }
}

fn install_compatible(
    shared: &Shared,
    owner: &super::Owners,
    cur: &mut Active,
    prepared: Prepared,
    track: &crate::player::dto::LocalTrackEntry,
) -> Result<(), String> {
    let (device, bit_perfect, epoch) = {
        let snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (
            snapshot.device.clone(),
            snapshot.bit_perfect_requested,
            snapshot.command_id,
        )
    };
    let source_count = owner.decoder.progress.produced.load(Ordering::Acquire);
    let device_rate = cur
        .opened
        .signal_path
        .session
        .as_ref()
        .and_then(|s| s.accepted_format.as_ref())
        .map_or(cur.dec.rate, |f| f.sample_rate);
    let marker = ((u128::from(source_count) * u128::from(device_rate))
        / u128::from(cur.dec.rate.max(1)))
    .min(u128::from(u64::MAX)) as u64;
    let generation = advance_generation(shared);
    cur.dec = prepared.info;
    cur.track_start = source_count;
    cur.duration_ms = track_duration_ms(&cur.dec, track);
    cur.opened.signal_path.source = Some(source_format(&req_for_decoder(
        &cur.dec,
        device,
        bit_perfect,
        track.is_preview,
    )));
    let mut header = super::block_header(shared, &cur.dec, &cur.opened, 0);
    header.token = TransportToken {
        command_id: epoch,
        generation,
        track: prepared.identity,
    };
    cur.ledger.append(Segment {
        marker,
        origin: 0,
        rate: cur.dec.rate,
        total: cur.dec.total,
        index: prepared.index,
        duration_ms: cur.duration_ms,
        generation,
        track: prepared.identity,
        signal_path: cur.opened.signal_path.clone(),
    });
    owner.decoder.install_prepared(header, epoch)?;
    cur.preparation_attempted = false;
    owner.decoder.run(true);
    Ok(())
}
