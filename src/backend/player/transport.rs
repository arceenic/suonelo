mod actions;
mod model;
mod open_target;
mod playback;
mod session;
mod sleep;
mod state;

use super::decoder_owner::{DecoderInfo as PlayerDecoder, DecoderOwner};

use super::dto::{PlayerPlaybackState, PlayerTrackIdentity};
use super::ledger::PresentationLedger;
use super::output::owner::{AcceptedOutput, OutputOwner};
use super::{Cmd, Shared};
use actions::handle_cmd;
use model::{
    advance_generation, format_key, req_for_decoder, sample_to_ms, track_duration_ms,
    track_identity,
};
use playback::step_audio;
use session::{open_and_set, prime_at, set_output_cmd};
use state::{
    block_header, clear_active, install_live_volume, segment_for, set_error, set_idle,
    set_output_issue, update_checkpoint,
};
use std::sync::Arc;
use std::time::Instant;

struct Active {
    dec: PlayerDecoder,
    opened: AcceptedOutput,
    duration_ms: u64,
    format_key: (u32, u16, u8, bool, bool),
    ledger: PresentationLedger,
    prepared: Option<Prepared>,
    track_start: u64,
    recovery_attempted: bool,
    preparation_attempted: bool,
    prepare_error: Option<String>,
}
struct Prepared {
    info: PlayerDecoder,
    index: usize,
    identity: PlayerTrackIdentity,
    queue_revision: u64,
    compatible: bool,
}
struct Owners {
    output: OutputOwner,
    decoder: DecoderOwner,
}
impl Owners {
    fn open(
        &self,
        request: &super::output::OutputRequest,
        epoch: u64,
    ) -> Result<AcceptedOutput, String> {
        self.output.open(request, epoch)
    }
}

pub(super) fn worker_loop(shared: Arc<Shared>) {
    let owner = Owners {
        output: OutputOwner::new(
            shared.opener.clone(),
            shared.control.clone(),
            shared.command_sequence.clone(),
            shared.volume_bits.clone(),
        ),
        decoder: DecoderOwner::new(
            shared.control.clone(),
            shared.command_sequence.clone(),
            shared.producer_waits.clone(),
            shared.decoder_opener.clone(),
        ),
    };
    let mut active: Option<Active> = None;
    let mut last_tick = Instant::now();
    loop {
        loop {
            let cmd = {
                let mut q = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(c) = q.pop_front() {
                    c
                } else {
                    let is_playing = shared
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .state
                        == PlayerPlaybackState::Playing;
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
                if let Err(error) = owner.output.release_all() {
                    shared
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .error = Some(error);
                }
                set_idle(&shared);
                return;
            }
            handle_cmd(&shared, &owner, &mut active, cmd.command, &mut last_tick);
        }
        {
            let queued = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
            if !queued.is_empty() {
                continue;
            }
            shared.control.arm();
        }
        owner.decoder.thread().unpark();
        if let Some(cur) = active.as_ref() {
            cur.opened.sink.wake();
        }
        step_audio(&shared, &owner, &mut active, &mut last_tick);
        let queued = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
        if queued.is_empty() {
            let _ = shared
                .wake
                .wait_timeout(queued, std::time::Duration::from_millis(25));
        }
    }
}
