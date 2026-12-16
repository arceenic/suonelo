use super::Session;
use crate::player::blocks::{BlockHeader, NegotiatedPcm, OutputPipe};
use crate::player::control::ControlSignal;
use std::sync::atomic::{AtomicU32, Ordering};

pub(super) fn render_one(
    cur: &mut Session,
    volume: &AtomicU32,
    control: &ControlSignal,
) -> Result<bool, String> {
    if control.cancelled.load(Ordering::Acquire) {
        return Ok(false);
    }
    if cur.pipe.is_none() {
        return Ok(false);
    }
    if cur.pending.is_none() {
        let pipe = cur.pipe.as_mut().expect("pipe presence checked above");
        cur.pending = pipe.blocks.pop().ok().map(|block| (block, 0));
    }
    let Some(header) = cur.pending.as_ref().map(|(block, _)| block.header) else {
        return Ok(false);
    };
    validate_block(cur, &header)?;
    let token = header.token;
    if cur
        .token
        .is_some_and(|old| token.generation < old.generation)
    {
        if let Some(pipe) = cur.pipe.as_mut() {
            return_pending(pipe, &mut cur.pending)?;
        }
        return Ok(true);
    }
    cur.token = Some(token);
    cur.opened.sink.set_context(BlockHeader {
        source_frame_origin: header.source_frame_origin
            + cur.pending.as_ref().map_or(0, |(_, o)| *o) as u64,
        source_frames: header
            .source_frames
            .saturating_sub(cur.pending.as_ref().map_or(0, |(_, o)| *o) as u32),
        ..header
    });
    let offset_val = cur.pending.as_ref().map_or(0, |(_, o)| *o);
    let accepted = {
        let (block, _) = cur.pending.as_ref().expect("pending block present");
        cur.opened
            .sink
            .write(block.view(offset_val), volume, &control.cancelled)?
    };
    let remaining = header.source_frames as usize - offset_val;
    if accepted > remaining {
        return Err("Native sink accepted more source frames than supplied.".into());
    }
    let next_offset = offset_val + accepted;
    if let Some((_, offset)) = cur.pending.as_mut() {
        *offset = next_offset;
    }
    cur.measurements.publish(cur.opened.sink.measurement());
    if next_offset == header.source_frames as usize
        && let Some(pipe) = cur.pipe.as_mut()
    {
        return_pending(pipe, &mut cur.pending)?;
    }
    Ok(accepted > 0)
}

fn validate_block(cur: &Session, header: &BlockHeader) -> Result<(), String> {
    if header.session_id != cur.id {
        return Err("PCM belongs to a retired output session.".into());
    }
    let accepted = cur
        .opened
        .signal_path
        .session
        .as_ref()
        .and_then(|session| session.accepted_format.as_ref())
        .map(NegotiatedPcm::from);
    if header.output_format != accepted || header.source_rate == 0 {
        return Err("PCM format does not belong to the accepted output session.".into());
    }
    Ok(())
}

fn return_pending(
    pipe: &mut OutputPipe,
    pending: &mut Option<(crate::player::blocks::PcmBlock, usize)>,
) -> Result<(), String> {
    let (block, _) = pending.take().expect("pending slot");
    pipe.returned
        .push(block)
        .map_err(|_| "PCM return capacity invariant failed.")?;
    pipe.decoder_thread.unpark();
    Ok(())
}

pub(super) fn return_slots(cur: &mut Session) -> Result<(), String> {
    if let Some(pipe) = cur.pipe.as_mut() {
        if let Some((block, _)) = cur.pending.take() {
            pipe.returned
                .push(block)
                .map_err(|_| "PCM return capacity invariant failed.")?;
        }
        while let Ok(block) = pipe.blocks.pop() {
            pipe.returned
                .push(block)
                .map_err(|_| "PCM return capacity invariant failed.")?;
        }
        pipe.decoder_thread.unpark();
    }
    Ok(())
}

pub(super) fn session_mut(active: &mut Option<Session>, id: u64) -> Result<&mut Session, String> {
    active
        .as_mut()
        .filter(|cur| cur.id == id)
        .ok_or_else(|| "Output session retired.".into())
}
