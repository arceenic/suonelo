use super::Session;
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
    let Some(pipe) = cur.pipe.as_mut() else {
        return Ok(false);
    };
    if cur.pending.is_none() {
        cur.pending = pipe.blocks.pop().ok().map(|block| (block, 0));
    }
    let Some((block, offset)) = cur.pending.as_mut() else {
        return Ok(false);
    };
    if block.header.session_id != cur.id {
        return Err("PCM belongs to a retired output session.".into());
    }
    let accepted = cur
        .opened
        .signal_path
        .session
        .as_ref()
        .and_then(|session| session.accepted_format.as_ref())
        .map(crate::player::blocks::NegotiatedPcm::from);
    if block.header.output_format != accepted || block.header.source_rate == 0 {
        return Err("PCM format does not belong to the accepted output session.".into());
    }
    let token = block.header.token;
    if cur
        .token
        .is_some_and(|old| token.generation < old.generation)
    {
        let (block, _) = cur.pending.take().expect("pending slot");
        pipe.returned
            .push(block)
            .map_err(|_| "PCM return capacity invariant failed.")?;
        pipe.decoder_thread.unpark();
        return Ok(true);
    }
    cur.token = Some(token);
    cur.opened
        .sink
        .set_context(crate::player::blocks::BlockHeader {
            source_frame_origin: block.header.source_frame_origin + *offset as u64,
            source_frames: block.header.source_frames.saturating_sub(*offset as u32),
            ..block.header
        });
    let accepted = cur
        .opened
        .sink
        .write(block.view(*offset), volume, &control.cancelled)?;
    let remaining = block.header.source_frames as usize - *offset;
    if accepted > remaining {
        return Err("Native sink accepted more source frames than supplied.".into());
    }
    *offset += accepted;
    cur.measurements.publish(cur.opened.sink.measurement());
    if *offset == block.header.source_frames as usize {
        let (block, _) = cur.pending.take().expect("pending slot");
        pipe.returned
            .push(block)
            .map_err(|_| "PCM return capacity invariant failed.")?;
        pipe.decoder_thread.unpark();
    }
    Ok(accepted > 0)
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
