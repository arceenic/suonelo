use super::decoder::PlayerDecoder;
use super::dto::{LocalTrackEntry, PlayerEvent, PlayerPlaybackState, PlayerSnapshot, PlayerTick, PlayerTrackIdentity, PresentationClockDto, SignalPathDto};
use super::output::{OpenedOutput, OutputRequest, load_volume, source_format};
use super::{Cmd, Shared, emit_event};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

struct Active {
    dec: PlayerDecoder,
    opened: OpenedOutput,
    duration_ms: u64,
    format_key: (u32, u16, u8, bool, bool),
}

pub(super) fn worker_loop(shared: Arc<Shared>) {
    let mut active: Option<Active> = None;
    let mut last_tick = Instant::now();
    loop {
        loop {
            let cmd = {
                let mut q = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(c) = q.pop_front() {
                    c
                } else {
                    let is_playing = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).state == PlayerPlaybackState::Playing;
                    if active.is_some() && is_playing {
                        break;
                    }
                    let _g = shared.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            };
            {
                let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                g.command_id = cmd.id;
            }
            if matches!(cmd.command, Cmd::Shutdown) {
                clear_active(&shared, &mut active);
                set_idle(&shared);
                return;
            }
            handle_cmd(&shared, &mut active, cmd.command, &mut last_tick);
        }
        shared.cancel_write.store(false, Ordering::Release);
        step_audio(&shared, &mut active, &mut last_tick);
    }
}

fn clear_active(shared: &Shared, active: &mut Option<Active>) {
    *shared.live_volume.lock().unwrap_or_else(|e| e.into_inner()) = None;
    shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).signal_path = SignalPathDto::default();
    *active = None;
}

fn install_live_volume(shared: &Shared, opened: &OpenedOutput) {
    let session = opened.signal_path.session.as_ref();
    let binding = super::ActiveGain { session_id: session.map(|s| s.id),
        unity_gain: session.is_some_and(|s| s.unity_gain), control: opened.volume_control.clone() };
    let mut live = shared.live_volume.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(apply) = &binding.control {
        apply(if binding.unity_gain { 1.0 } else { load_volume(&shared.volume_bits) });
    }
    *live = Some(binding);
}

fn step_audio(shared: &Shared, active: &mut Option<Active>, last_tick: &mut Instant) {
    enum Step { Done, Eof, Err(String) }
    let res = match active.as_mut() {
        None => return,
        Some(cur) => {
            let chunk_frames = (cur.dec.sample_rate() / 100).clamp(256, 2048) as usize;
            match cur.dec.next_chunk(chunk_frames) {
            Ok(None) => Step::Eof,
            Err(e) => Step::Err(e),
            Ok(Some(frames)) => match cur.opened.sink.write(frames, &shared.volume_bits, &shared.cancel_write) {
                Err(e) => Step::Err(e),
                Ok(_) => {
                    if !shared.cancel_write.load(Ordering::Relaxed) {
                        let pos_ms = sample_to_ms(cur.dec.current_sample(), cur.dec.sample_rate());
                        shared.position_ms.store(pos_ms, Ordering::Relaxed);
                        shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).position_ms = pos_ms;
                        if last_tick.elapsed() >= Duration::from_millis(60) {
                            let tick = {
                                let g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                PlayerTick { command_id: g.command_id, generation: g.generation, track: g.track,
                                    clock: g.clock, position_ms: pos_ms }
                            };
                            emit_event(shared, PlayerEvent::Tick(tick));
                            *last_tick = Instant::now();
                        }
                    }
                    Step::Done
                }
            },
        }},
    };
    match res {
        Step::Done => {}
        Step::Eof => finish_or_advance(shared, active, last_tick),
        Step::Err(err) => { clear_active(shared, active); set_error(shared, err); }
    }
}

fn finish_or_advance(shared: &Shared, active: &mut Option<Active>, last_tick: &mut Instant) {
    let (next_idx, queue, device, bit_perfect) = {
        let g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (g.index + 1, g.queue.clone(), g.device.clone(), g.bit_perfect_requested)
    };
    if next_idx >= queue.len() {
        if let Some(cur) = active.as_mut() { let _ = cur.opened.sink.drain(&shared.cancel_write); }
        if !shared.cancel_write.load(Ordering::Relaxed) {
            clear_active(shared, active);
            set_idle(shared);
        }
        return;
    }
    let track = &queue[next_idx];
    match PlayerDecoder::open(Path::new(&track.path)) {
        Ok(dec) => {
            let key = format_key(&dec, track.is_preview);
            let same_fmt = active.as_ref().is_some_and(|a| a.format_key == key);
            let duration_ms = track_duration_ms(&dec, track);
            if same_fmt && let Some(cur) = active.as_mut() {
                cur.opened.signal_path.source = Some(source_format(&req_for_decoder(&dec, device.clone(), bit_perfect, track.is_preview)));
                cur.dec = dec;
                cur.duration_ms = duration_ms;
                let snap = commit_playing(shared, next_idx, 0, duration_ms, cur.opened.signal_path.clone());
                *last_tick = Instant::now();
                emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
            } else {
                if let Some(mut old) = active.take() {
                    *shared.live_volume.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let _ = old.opened.sink.drain(&shared.cancel_write);
                    shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).signal_path = SignalPathDto::default();
                }
                if !shared.cancel_write.load(Ordering::Relaxed) {
                    open_and_set(shared, active, track, next_idx, device, bit_perfect, last_tick);
                }
            }
        }
        Err(err) => { clear_active(shared, active); set_error(shared, err); }
    }
}

fn handle_cmd(shared: &Shared, active: &mut Option<Active>, cmd: Cmd, last_tick: &mut Instant) {
    match cmd {
        Cmd::Shutdown => {}
        Cmd::Load { queue, index, device, bit_perfect, reply } => {
            clear_active(shared, active);
            let loading = {
                let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                g.generation += 1;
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
                open_and_set(shared, active, track, index, device, bit_perfect, last_tick);
            } else {
                set_error(shared, "Track index out of range.".into());
            }
            reply_snapshot(shared, reply);
        }
        Cmd::TogglePause { reply } => { toggle_pause_cmd(shared, active, last_tick); reply_snapshot(shared, reply); }
        Cmd::Seek { position_ms, reply } => { seek_cmd(shared, active, position_ms); reply_snapshot(shared, reply); }
        Cmd::Step { delta, reply } => { step_cmd(shared, active, delta, last_tick); reply_snapshot(shared, reply); }
        Cmd::Stop { reply } => { clear_active(shared, active); set_idle(shared); reply_snapshot(shared, reply); }
        Cmd::SetOutput { device, bit_perfect, reply } => { set_output_cmd(shared, active, device, bit_perfect); reply_snapshot(shared, reply); }
    }
}

fn reply_snapshot(shared: &Shared, reply: std::sync::mpsc::SyncSender<PlayerSnapshot>) {
    let snap = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).publish();
    let _ = reply.send(snap);
}

fn open_and_set(shared: &Shared, active: &mut Option<Active>, track: &LocalTrackEntry, index: usize, device: Option<String>, bit_perfect: bool, last_tick: &mut Instant) {
    match PlayerDecoder::open(Path::new(&track.path)) {
        Ok(dec) => {
            let req = req_for_decoder(&dec, device, bit_perfect, track.is_preview);
            match (shared.opener)(&req) {
                Ok(opened) => {
                    install_live_volume(shared, &opened);
                    let duration_ms = track_duration_ms(&dec, track);
                    let snap = commit_playing(shared, index, 0, duration_ms, opened.signal_path.clone());
                    *active = Some(Active { format_key: format_key(&dec, track.is_preview), dec, opened, duration_ms });
                    *last_tick = Instant::now();
                    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
                }
                Err(err) => { clear_active(shared, active); set_error(shared, err); }
            }
        }
        Err(err) => { clear_active(shared, active); set_error(shared, err); }
    }
}

fn toggle_pause_cmd(shared: &Shared, active: &mut Option<Active>, last_tick: &mut Instant) {
    let cur_state = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).state;
    if cur_state == PlayerPlaybackState::Playing {
        if let Some(cur) = active.as_mut() { let _ = cur.opened.sink.pause(); }
        let snap = {
            let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.state = PlayerPlaybackState::Paused;
            g.publish()
        };
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    } else if let Some(cur) = active.as_mut() {
        if let Err(err) = cur.opened.sink.resume() { set_error(shared, err); clear_active(shared, active); return; }
        let snap = {
            let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.state = PlayerPlaybackState::Playing;
            g.error = None;
            g.publish()
        };
        *last_tick = Instant::now();
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    } else {
        let (q, idx, dev, bp) = {
            let g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            (g.queue.clone(), g.index, g.device.clone(), g.bit_perfect_requested)
        };
        if let Some(track) = q.get(idx) {
            open_and_set(shared, active, track, idx, dev, bp, last_tick);
        }
    }
}

fn seek_cmd(shared: &Shared, active: &mut Option<Active>, position_ms: u64) {
    shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).generation += 1;
    if let Some(cur) = active.as_mut() {
        let clamped = position_ms.min(cur.duration_ms);
        let sample = (clamped * u64::from(cur.dec.sample_rate())) / 1_000;
        if let Err(err) = cur.opened.sink.flush().and_then(|()| cur.dec.seek_to_sample(sample)) {
            clear_active(shared, active);
            set_error(shared, err);
            return;
        }
        shared.position_ms.store(clamped, Ordering::Relaxed);
        let snap = {
            let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.position_ms = clamped;
            g.publish()
        };
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    }
}

fn step_cmd(shared: &Shared, active: &mut Option<Active>, delta: isize, last_tick: &mut Instant) {
    let (q, cur_idx, dev, bp) = {
        let g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (g.queue.clone(), g.index, g.device.clone(), g.bit_perfect_requested)
    };
    let next_idx = cur_idx.checked_add_signed(delta);
    if let Some(idx) = next_idx && let Some(track) = q.get(idx) {
        clear_active(shared, active);
        {
            let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.generation += 1;
            g.index = idx;
            g.track = Some(track_identity(track));
            g.position_ms = 0;
            g.duration_ms = 0;
            g.clock = PresentationClockDto::default();
            g.state = PlayerPlaybackState::Loading;
        }
        open_and_set(shared, active, track, idx, dev, bp, last_tick);
    } else if delta > 0 {
        clear_active(shared, active);
        set_idle(shared);
    }
}

fn set_output_cmd(shared: &Shared, active: &mut Option<Active>, device: Option<String>, bit_perfect: bool) {
    let (was_playing, is_preview, checkpoint) = {
        let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        g.generation += 1;
        g.device = device.clone();
        g.bit_perfect_requested = bit_perfect;
        (g.state == PlayerPlaybackState::Playing, g.queue.get(g.index).is_some_and(|t| t.is_preview), g.checkpoint())
    };
    if let Some(mut cur) = active.take() {
        *shared.live_volume.lock().unwrap_or_else(|e| e.into_inner()) = None;
        shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).signal_path = SignalPathDto::default();
        drop(cur.opened);
        let frame = checkpoint.clock.source_frame.unwrap_or_else(||
            checkpoint.position_ms.saturating_mul(u64::from(cur.dec.sample_rate())) / 1_000);
        if let Err(err) = cur.dec.seek_to_sample(frame) { set_error(shared, err); return; }
        let req = req_for_decoder(&cur.dec, device, bit_perfect, is_preview);
        match (shared.opener)(&req) {
            Ok(mut opened) => {
                install_live_volume(shared, &opened);
                if !was_playing { let _ = opened.sink.pause(); }
                let sp = opened.signal_path.clone();
                cur.opened = opened;
                *active = Some(cur);
                let snap = {
                    let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    g.signal_path = sp;
                    g.error = None;
                    g.publish()
                };
                emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
            }
            Err(err) => set_error(shared, err),
        }
    } else {
        let snap = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).publish();
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    }
}

fn format_key(dec: &PlayerDecoder, is_preview: bool) -> (u32, u16, u8, bool, bool) {
    (dec.sample_rate(), dec.channels(), dec.bits_per_sample(), dec.is_lossless(), is_preview)
}

fn req_for_decoder(dec: &PlayerDecoder, device_id: Option<String>, bit_perfect: bool, is_preview: bool) -> OutputRequest {
    OutputRequest {
        device_id, bit_perfect, sample_rate: dec.sample_rate(),
        channels: dec.channels(), bits_per_sample: dec.bits_per_sample(),
        is_lossless: dec.is_lossless(), is_preview,
    }
}

fn track_duration_ms(dec: &PlayerDecoder, track: &LocalTrackEntry) -> u64 {
    let total = dec.total_samples();
    if total > 0 && dec.sample_rate() > 0 { sample_to_ms(total, dec.sample_rate()) } else { u64::from(track.duration_secs) * 1_000 }
}

fn track_identity(track: &LocalTrackEntry) -> PlayerTrackIdentity {
    PlayerTrackIdentity { job_id: track.job_id, file_id: track.file_id }
}

fn sample_to_ms(sample: u64, rate: u32) -> u64 {
    if rate == 0 { 0 } else { (sample * 1_000) / u64::from(rate) }
}

fn commit_playing(shared: &Shared, index: usize, position_ms: u64, duration_ms: u64, signal_path: SignalPathDto) -> PlayerSnapshot {
    shared.position_ms.store(position_ms, Ordering::Relaxed);
    let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
    if g.index != index || g.track != g.queue.get(index).map(track_identity) { g.generation += 1; }
    g.state = PlayerPlaybackState::Playing;
    g.index = index;
    g.track = g.queue.get(index).map(track_identity);
    g.clock = PresentationClockDto::default();
    g.position_ms = position_ms;
    g.duration_ms = duration_ms;
    g.signal_path = signal_path;
    g.error = None;
    g.publish()
}

fn set_idle(shared: &Shared) {
    shared.position_ms.store(0, Ordering::Relaxed);
    let snap = {
        let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        g.generation += 1;
        g.state = PlayerPlaybackState::Idle;
        g.track = None;
        g.position_ms = 0;
        g.signal_path = SignalPathDto::default();
        g.clock = PresentationClockDto::default();
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}

fn set_error(shared: &Shared, err: String) {
    let snap = {
        let mut g = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        g.state = PlayerPlaybackState::Error;
        g.signal_path = SignalPathDto::default();
        g.clock = PresentationClockDto::default();
        g.error = Some(err);
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
}
