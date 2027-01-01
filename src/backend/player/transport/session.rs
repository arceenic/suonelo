use super::topology::{
    ResolvedTarget, TopologyState, clear_pinned_bluetooth, resolve_target_device,
    should_reset_pin_on_disconnect,
};
use super::{
    Active, PlayerDecoder, advance_generation, block_header, clear_active, install_live_volume,
    req_for_decoder, segment_for, set_output_issue, track_duration_ms, update_checkpoint,
};
use crate::player::Shared;
use crate::player::blocks::create_pipe;
use crate::player::dto::{AudioDeviceDto, PlayerPlaybackState};
use crate::player::ledger::PresentationLedger;
use crate::player::library::PinnedOutput;
use std::path::Path;
use std::sync::atomic::Ordering;

pub(super) use super::notices::OpenNoticePolicy;
pub(super) use super::open_target::{OpenTarget, SourceOrigin};

pub(super) fn open_and_set(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    target: OpenTarget<'_>,
    policy: OpenNoticePolicy,
) {
    let epoch = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .command_id;
    shared
        .desired_playing
        .store(target.playing, Ordering::Release);
    if let Err(error) = open_and_prime(shared, owner, active, topo, target, policy, epoch) {
        clear_active(shared, active);
        if shared.command_sequence.load(Ordering::Acquire) == epoch {
            super::log::log_output_event(
                &shared.debug_log,
                crate::debug_log::LogStatus::Error,
                crate::debug_log::DebugLogVerbosity::Minimal,
                "Audio output open failed",
                Some(error.clone()),
            );
            set_output_issue(shared, error);
        }
    }
}

struct ResolvedOpenTarget {
    device_id: Option<String>,
    pinned_absent: Option<bool>,
    pinned_id: Option<String>,
    reset_bluetooth_pin: Option<(String, Option<String>)>,
    devices: Vec<AudioDeviceDto>,
}

fn resolve_open_target(
    shared: &Shared,
    topo: &mut TopologyState,
    device: Option<String>,
) -> Result<ResolvedOpenTarget, String> {
    if !shared.backend.reports_device_topology() {
        return Ok(ResolvedOpenTarget {
            device_id: device,
            pinned_absent: None,
            pinned_id: None,
            reset_bluetooth_pin: None,
            devices: Vec::new(),
        });
    }
    let devices = shared.backend.list_devices()?;
    match resolve_target_device(device.as_deref(), &devices) {
        ResolvedTarget::Direct(dev) => {
            topo.record_observed(dev.id.clone(), dev.supports_exclusive);
            let id = dev.id.clone();
            if device.is_some() {
                let changed = {
                    let mut g = shared
                        .snapshot
                        .lock()
                        .expect("player snapshot mutex poisoned");
                    let changed = g.device_name.as_deref() != Some(dev.name.as_str())
                        || g.pinned_device_transport != Some(dev.transport_kind);
                    g.device_name = Some(dev.name.clone());
                    g.pinned_device_transport = Some(dev.transport_kind);
                    changed
                };
                if changed {
                    crate::player::notify_pin_metadata_synced(
                        shared,
                        &dev.id,
                        &dev.name,
                        dev.transport_kind,
                    );
                }
            }
            Ok(ResolvedOpenTarget {
                device_id: Some(id),
                pinned_absent: Some(false),
                pinned_id: None,
                reset_bluetooth_pin: None,
                devices,
            })
        }
        ResolvedTarget::PinnedFallbackToDefault {
            pinned_id,
            default_device,
        } => {
            topo.record_observed(default_device.id.clone(), default_device.supports_exclusive);
            let pinned_transport = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned")
                .pinned_device_transport;
            if should_reset_pin_on_disconnect(pinned_transport) {
                let prev_name = clear_pinned_bluetooth(shared, pinned_id, false);
                return Ok(ResolvedOpenTarget {
                    device_id: Some(default_device.id.clone()),
                    pinned_absent: Some(false),
                    pinned_id: None,
                    reset_bluetooth_pin: Some((pinned_id.to_owned(), prev_name)),
                    devices,
                });
            }
            Ok(ResolvedOpenTarget {
                device_id: Some(default_device.id.clone()),
                pinned_absent: Some(true),
                pinned_id: Some(pinned_id.to_owned()),
                reset_bluetooth_pin: None,
                devices,
            })
        }
        ResolvedTarget::NoneAvailable => Err("No audio output device available.".into()),
    }
}

fn open_and_prime(
    shared: &Shared,
    owner: &super::Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    target: OpenTarget<'_>,
    policy: OpenNoticePolicy,
    epoch: u64,
) -> Result<(), String> {
    let OpenTarget {
        track,
        index,
        device,
        bit_perfect,
        origin,
        playing,
        is_fresh_start,
    } = target;
    let dec = owner.decoder.open(Path::new(&track.path), epoch)?;
    let ResolvedOpenTarget {
        device_id: actual_device,
        pinned_absent,
        pinned_id,
        reset_bluetooth_pin,
        devices,
    } = resolve_open_target(shared, topo, device)?;
    let pinned_fallback = pinned_absent == Some(true);
    let request = req_for_decoder(&dec, actual_device, bit_perfect, track.is_preview);
    let mut opened = owner.open(&request, epoch)?;
    if pinned_fallback && let Some(session) = opened.signal_path.session.as_mut() {
        session.fallback_to_system_default = true;
    }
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
    let primed =
        super::state::primed_active(dec, opened, actual, index, duration_ms, generation, track);
    let cur = active.insert(primed);
    start_playback(owner, cur, playing)?;
    let effective_policy = match (policy, reset_bluetooth_pin) {
        (OpenNoticePolicy::Standard, Some((pinned_id, device_name))) => {
            OpenNoticePolicy::PinnedResetToDefault {
                pinned_id,
                device_name,
            }
        }
        (OpenNoticePolicy::Standard, None)
            if pinned_fallback
                && pinned_id
                    .as_deref()
                    .is_none_or(|id| topo.notices.should_notify_pinned_fallback(id)) =>
        {
            OpenNoticePolicy::PinnedFallback
        }
        (other, _) => other,
    };
    topo.notices.emit_open_notices(
        shared,
        &cur.opened.signal_path,
        &devices,
        playing,
        effective_policy,
    );
    let state = if playing {
        PlayerPlaybackState::Playing
    } else {
        PlayerPlaybackState::Paused
    };
    let snapshot = super::state::commit_opened(shared, cur, state, pinned_absent);
    if is_fresh_start {
        super::log::log_track_started(
            &shared.debug_log,
            track,
            &cur.opened.signal_path,
            snapshot.device_name.as_deref(),
            false,
        );
    }
    if cur.opened.signal_path.mode == crate::player::dto::SignalPathMode::FallbackShared {
        super::log::log_fallback_shared(
            &shared.debug_log,
            &cur.opened.signal_path,
            snapshot.device_name.as_deref(),
        );
    }
    crate::player::emit_event(
        shared,
        crate::player::dto::PlayerEvent::Snapshot(Box::new(snapshot)),
    );
    Ok(())
}

fn start_playback(owner: &super::Owners, cur: &Active, playing: bool) -> Result<(), String> {
    if playing {
        cur.opened.sink.resume()?;
    } else {
        cur.opened.sink.pause()?;
    }
    owner.decoder.run(playing);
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
        period,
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
    topo: &mut TopologyState,
    output: PinnedOutput,
) {
    let PinnedOutput {
        device,
        device_name,
        device_transport,
        bit_perfect,
    } = output;
    if active.is_none() && !shared.desired_playing.load(Ordering::Acquire) {
        let snapshot = {
            let mut snapshot = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            snapshot.device = device;
            snapshot.device_name = device_name;
            snapshot.pinned_device_transport = device_transport;
            snapshot.pinned_device_absent = false;
            snapshot.pinned_device_reconnecting = false;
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
        let mut snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let checkpoint = snapshot.checkpoint();
        snapshot.generation = advance_generation(shared);
        snapshot.device = device.clone();
        snapshot.device_name = device_name;
        snapshot.pinned_device_transport = device_transport;
        snapshot.pinned_device_absent = false;
        snapshot.pinned_device_reconnecting = false;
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
        topo,
        OpenTarget {
            track: &track,
            index,
            device,
            bit_perfect,
            origin: SourceOrigin::checkpoint(&checkpoint),
            playing: was_playing,
            is_fresh_start: false,
        },
        OpenNoticePolicy::Standard,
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
        .expect("player snapshot mutex poisoned")
        .command_id;
    owner.decoder.pause(epoch)?;
    let current = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .track;
    if current != Some(cur.ledger.latest().track) {
        let track = {
            let snapshot = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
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
        .expect("player snapshot mutex poisoned")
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
