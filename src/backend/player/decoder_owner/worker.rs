use super::preparation::Preparation;
use super::{Command, DecoderInfo, DecoderProgress};
use crate::player::blocks::{BlockHeader, DecoderPipe, PcmBlock};
use crate::player::control::ControlSignal;
use crate::player::decoder::PlayerDecoder;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

struct Active {
    decoder: PlayerDecoder,
    pipe: Option<DecoderPipe>,
    spare: Option<PcmBlock>,
    header: Option<BlockHeader>,
    period: usize,
    running: bool,
}

pub(super) fn decoder_loop(
    rx: mpsc::Receiver<Command>,
    control: Arc<ControlSignal>,
    sequence: Arc<AtomicU64>,
    progress: Arc<DecoderProgress>,
    opener: crate::player::DecoderOpener,
) {
    let mut active: Option<Active> = None;
    let mut prepared: Option<PlayerDecoder> = None;
    let preparation = Preparation::new(opener.clone(), thread::current(), sequence.clone());
    loop {
        while let Ok(command) = rx.try_recv() {
            if !handle(
                command,
                &mut active,
                &mut prepared,
                &preparation,
                &sequence,
                &progress,
                &opener,
            ) {
                return;
            }
        }
        while let Some(completion) = preparation.completed() {
            let result = if completion.epoch == sequence.load(Ordering::Acquire) {
                completion.decoded.map(|decoder| {
                    let info = DecoderInfo::read(&decoder);
                    prepared = Some(decoder);
                    info
                })
            } else {
                Err("Transport operation superseded.".into())
            };
            let _ = completion.reply.send(result);
        }
        let Some(cur) = active.as_mut() else {
            thread::park();
            continue;
        };
        if !cur.running
            || control.cancelled.load(Ordering::Acquire)
            || progress.eof.load(Ordering::Acquire)
        {
            thread::park();
            continue;
        }
        match produce(cur, &progress) {
            Ok(true) => {}
            Ok(false) => thread::park(),
            Err(error) => {
                *progress.error.lock().expect("decoder error mutex poisoned") = Some(error);
                cur.running = false;
            }
        }
    }
}

fn produce(cur: &mut Active, progress: &DecoderProgress) -> Result<bool, String> {
    let Some(pipe) = cur.pipe.as_mut() else {
        return Ok(false);
    };
    let mut block = match cur.spare.take().or_else(|| pipe.returned.pop().ok()) {
        Some(block) => block,
        None => {
            progress.slot_waits.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        }
    };
    let origin = cur.decoder.current_sample();
    let frames = match cur.decoder.next_chunk(cur.period)? {
        Some(frames) => frames,
        None => {
            cur.spare = Some(block);
            progress.eof.store(true, Ordering::Release);
            return Ok(false);
        }
    };
    let header = cur.header.expect("bound decoder format");
    let count = frames.frame_count(usize::from(header.channels)) as u32;
    block.copy_from(
        frames,
        BlockHeader {
            source_frame_origin: origin,
            source_frames: count,
            ..header
        },
    )?;
    pipe.blocks
        .push(block)
        .map_err(|_| "PCM publication capacity invariant failed.")?;
    progress
        .produced
        .fetch_add(u64::from(count), Ordering::Release);
    pipe.output_thread.unpark();
    Ok(true)
}

fn prime(
    cur: &mut Active,
    frame: u64,
    header: BlockHeader,
    epoch: u64,
    sequence: &AtomicU64,
    progress: &DecoderProgress,
) -> Result<u64, String> {
    cur.running = false;
    cur.decoder.seek_to_sample(frame)?;
    let actual = cur.decoder.current_sample();
    cur.header = Some(header);
    progress.eof.store(false, Ordering::Release);
    progress.produced.store(0, Ordering::Release);
    // Flush returns slots before this command; decoding/discard happens before ACK.
    if !produce(cur, progress)? {
        if !progress.eof.load(Ordering::Acquire) {
            return Err("No PCM slot available for seek prime.".into());
        }
        if cur.decoder.exact_total_samples() != Some(actual) {
            return Err("Decoder reached EOF before priming the requested source frame.".into());
        }
    }
    if sequence.load(Ordering::Acquire) != epoch {
        return Err("Transport operation superseded.".into());
    }
    Ok(actual)
}

fn load(
    path: &std::path::Path,
    epoch: u64,
    sequence: &AtomicU64,
    progress: &DecoderProgress,
    active: &mut Option<Active>,
    opener: &crate::player::DecoderOpener,
) -> Result<DecoderInfo, String> {
    if sequence.load(Ordering::Acquire) != epoch {
        return Err("Transport operation superseded.".into());
    }
    let decoder = opener(path)?;
    if sequence.load(Ordering::Acquire) != epoch {
        return Err("Transport operation superseded.".into());
    }
    let info = DecoderInfo::read(&decoder);
    let (pipe, spare, header, period) = active.take().map_or((None, None, None, 512), |old| {
        (old.pipe, old.spare, old.header, old.period)
    });
    *active = Some(Active {
        decoder,
        pipe,
        spare,
        header,
        period,
        running: false,
    });
    progress.eof.store(false, Ordering::Release);
    Ok(info)
}

fn handle_bind(
    active: &mut Option<Active>,
    pipe: DecoderPipe,
    header: BlockHeader,
    frames: usize,
    progress: &DecoderProgress,
) -> Result<(), String> {
    let cur = active.as_mut().ok_or("No decoder selected.")?;
    cur.pipe = Some(pipe);
    cur.spare = None;
    cur.header = Some(header);
    cur.period = frames;
    progress.produced.store(0, Ordering::Release);
    progress.eof.store(false, Ordering::Release);
    Ok(())
}

fn handle_install_prepared(
    active: &mut Option<Active>,
    prepared: &mut Option<PlayerDecoder>,
    header: BlockHeader,
    progress: &DecoderProgress,
) -> Result<(), String> {
    let cur = active.as_mut().ok_or("No decoder selected.")?;
    cur.decoder = prepared
        .take()
        .ok_or("Prepared track no longer available.")?;
    cur.header = Some(header);
    cur.running = true;
    progress.eof.store(false, Ordering::Release);
    Ok(())
}

fn handle(
    command: Command,
    active: &mut Option<Active>,
    prepared: &mut Option<PlayerDecoder>,
    preparation: &Preparation,
    sequence: &AtomicU64,
    progress: &DecoderProgress,
    opener: &crate::player::DecoderOpener,
) -> bool {
    match command {
        Command::Shutdown => return false,
        Command::Load { path, epoch, reply } => {
            prepared.take();
            let _ = reply.send(load(&path, epoch, sequence, progress, active, opener));
        }
        Command::Bind {
            pipe,
            header,
            frames,
            reply,
        } => {
            let _ = reply.send(handle_bind(active, pipe, header, frames, progress));
        }
        Command::Seek {
            frame,
            header,
            epoch,
            reply,
        } => {
            let result = active
                .as_mut()
                .ok_or_else(|| "No decoder selected.".to_string())
                .and_then(|cur| prime(cur, frame, header, epoch, sequence, progress));
            let _ = reply.send(result);
        }
        Command::Run(running) => {
            if let Some(cur) = active.as_mut() {
                cur.running = running;
            }
        }
        Command::Pause { reply } => {
            if let Some(cur) = active.as_mut() {
                cur.running = false;
            }
            let _ = reply.send(Ok(()));
        }
        Command::Prepare { path, epoch, reply } => preparation.start(path, epoch, reply),
        Command::InstallPrepared { header, reply } => {
            let _ = reply.send(handle_install_prepared(active, prepared, header, progress));
        }
    }
    true
}
