use super::{
    Active, PlayerDecoder, advance_generation, block_header, clear_active, install_live_volume,
    req_for_decoder, segment_for, set_output_issue, track_duration_ms, update_checkpoint,
};
use crate::player::Shared;
use crate::player::blocks::create_pipe;
use crate::player::dto::PlayerPlaybackState;
use crate::player::ledger::PresentationLedger;
use std::path::Path;
use std::sync::atomic::Ordering;

pub(super) use super::open_target::{OpenTarget, SourceOrigin};

pub(super) fn open_and_set(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    target: OpenTarget<'_>,
) {
    let OpenTarget {
        track,
        index,
        device,
        bit_perfect,
        origin,
        playing,
    } = target;
    let epoch = shared
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .command_id;
    shared.desired_playing.store(playing, Ordering::Release);
    let result = owner
        .decoder
        .open(Path::new(&track.path), epoch)
        .and_then(|dec| {
            let request = req_for_decoder(&dec, device, bit_perfect, track.is_preview);
            let opened = owner.open(&request, epoch)?;
            if shared.command_sequence.load(Ordering::Acquire) != epoch {
                return Err("Transport operation superseded.".into());
            }
            let requested = origin.resolve(&dec);
            let duration_ms = track_duration_ms(&dec, track);
            let generation = super::state::begin_loading(shared, index, duration_ms);
            let header = block_header(shared, &dec, &opened, requested);
            bind_pipeline(owner, &dec, &opened, header, epoch)?;
            let actual = owner.decoder.seek(requested, header, epoch)?;
            if actual != requested {
                return Err("Decoder landed at a different initial source frame.".into());
            }
            install_live_volume(shared, &opened);
            *active = Some(super::state::primed_active(
                dec,
                opened,
                actual,
                index,
                duration_ms,
                generation,
                track,
            ));
            start_and_publish(
                shared,
                owner,
                active.as_ref().expect("primed output session"),
                playing,
            )?;
            Ok(())
        });
    if let Err(error) = result {
        clear_active(shared, active);
        if shared.command_sequence.load(Ordering::Acquire) == epoch {
            set_output_issue(shared, error);
        }
    }
}

fn start_and_publish(
    shared: &Shared,
    owner: &super::Owners,
    cur: &Active,
    playing: bool,
) -> Result<(), String> {
    if playing {
        cur.opened.sink.resume()?;
    } else {
        cur.opened.sink.pause()?;
    }
    owner.decoder.run(playing);
    let segment = cur.ledger.latest();
    let snapshot = super::state::commit_opened(
        shared,
        segment.index,
        segment.origin,
        cur.dec.rate,
        cur.duration_ms,
        cur.opened.signal_path.clone(),
        if playing {
            PlayerPlaybackState::Playing
        } else {
            PlayerPlaybackState::Paused
        },
    );
    crate::player::emit_event(
        shared,
        crate::player::dto::PlayerEvent::Snapshot(Box::new(snapshot)),
    );
    Ok(())
}

fn bind_pipeline(
    owner: &super::Owners,
    dec: &PlayerDecoder,
    opened: &crate::player::output::owner::AcceptedOutput,
    header: crate::player::blocks::BlockHeader,
    epoch: u64,
) -> Result<(), String> {
    let period = source_period(dec, opened);
    // One converted input slot plus converter staging and native2 periods; filter
    // lookahead is a separate measured bound, already included in downstream queue.
    let slots = if header
        .output_format
        .is_some_and(|format| format.rate != dec.rate)
    {
        1
    } else {
        2
    };
    let (producer, consumer) = create_pipe(
        header,
        8192,
        slots,
        owner.decoder.thread(),
        owner.output.thread(),
    );
    opened.sink.bind(consumer)?;
    owner.decoder.bind(producer, header, period, epoch)
}

fn source_period(
    decoder: &PlayerDecoder,
    output: &crate::player::output::owner::AcceptedOutput,
) -> usize {
    let rate = output
        .signal_path
        .session
        .as_ref()
        .and_then(|s| s.accepted_format.as_ref())
        .map_or(decoder.rate, |f| f.sample_rate);
    let period = output.sink.measurement().period_frames;
    if period == 0 {
        return (decoder.rate / 100).clamp(256, 2048) as usize;
    }
    source_period_frames(decoder.rate, rate, period)
}

fn source_period_frames(source_rate: u32, device_rate: u32, device_period: u32) -> usize {
    u64::from(device_period)
        .saturating_mul(u64::from(source_rate))
        .div_ceil(u64::from(device_rate.max(1)))
        .clamp(1, 2048) as usize
}

pub(super) fn set_output_cmd(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    device: Option<String>,
    bit_perfect: bool,
) {
    if active.is_none() && !shared.desired_playing.load(Ordering::Acquire) {
        let snapshot = {
            let mut snapshot = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snapshot.device = device;
            snapshot.bit_perfect_requested = bit_perfect;
            snapshot.publish()
        };
        crate::player::emit_event(
            shared,
            crate::player::dto::PlayerEvent::Snapshot(Box::new(snapshot)),
        );
        return;
    }
    // Even an unpausable old endpoint is closed below. Its final query must be
    // published before checkpoint capture, including an interrupted partial write.
    let _ = super::state::quiesce_active(shared, owner, active.as_ref());
    update_checkpoint(shared, active.as_mut());
    let (was_playing, checkpoint, track, index) = {
        let mut snapshot = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let checkpoint = snapshot.checkpoint();
        snapshot.generation = advance_generation(shared);
        snapshot.device = device.clone();
        snapshot.bit_perfect_requested = bit_perfect;
        (
            shared.desired_playing.load(Ordering::Acquire),
            checkpoint,
            snapshot.queue.get(snapshot.index).cloned(),
            snapshot.index,
        )
    };
    clear_active(shared, active);
    let Some(track) = track else {
        return;
    };
    open_and_set(
        shared,
        owner,
        active,
        OpenTarget {
            track: &track,
            index,
            device,
            bit_perfect,
            origin: SourceOrigin::checkpoint(&checkpoint),
            playing: was_playing,
        },
    );
}

pub(super) fn prime_at(
    shared: &Shared,
    owner: &super::Owners,
    cur: &mut Active,
    sample: u64,
) -> Result<(), String> {
    let epoch = shared
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .command_id;
    owner.decoder.pause(epoch)?;
    let current = shared
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .track;
    if current != Some(cur.ledger.latest().track) {
        let track = {
            let snapshot = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            snapshot.queue.get(snapshot.index).cloned()
        };
        let track = track.ok_or("Selected track no longer available.")?;
        cur.dec = owner.decoder.open(Path::new(&track.path), epoch)?;
    }
    let header = block_header(shared, &cur.dec, &cur.opened, sample);
    cur.opened.sink.flush(header.token)?;
    let actual = owner.decoder.seek(sample, header, epoch)?;
    if actual != cur.dec.total.map_or(sample, |total| sample.min(total)) {
        return Err("Decoder landed at a different source frame.".into());
    }
    shared
        .snapshot
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remember_origin(actual, cur.dec.rate);
    cur.track_start = 0;
    cur.prepared = None;
    cur.preparation_attempted = false;
    cur.prepare_error = None;
    cur.ledger = PresentationLedger::new(segment_for(shared, &cur.dec, &cur.opened, actual));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::source_period_frames;

    #[test]
    fn source_chunks_follow_small_device_periods_without_sixty_four_frame_floor() {
        assert_eq!(source_period_frames(44_100, 192_000, 32), 8);
        assert_eq!(source_period_frames(48_000, 192_000, 16), 4);
        assert_eq!(source_period_frames(192_000, 44_100, 32), 140);
        assert_eq!(source_period_frames(8_000, 192_000, 1), 1);
        for period in [1_u32, 8, 16, 32, 64, 128, 480] {
            let frames = source_period_frames(44_100, 192_000, period);
            // The only excess is rounding up to one whole source sample.
            assert!((frames as u64 * 192_000) < u64::from(period) * 44_100 + 192_000);
        }
    }
}
