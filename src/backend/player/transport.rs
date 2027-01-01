mod actions;
mod log;
mod model;
mod notices;
mod open_target;
mod playback;
mod seek;
mod session;
mod sleep;
mod state;
mod topology;
mod topology_model;

pub(super) use topology_model::should_reset_pin_on_disconnect;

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
    last_logged_underruns: u64,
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

fn next_command(
    shared: &Shared,
    active: &Option<Active>,
    grace_deadline: Option<Instant>,
) -> Option<super::QueuedCommand> {
    loop {
        let mut q = shared.cmds.lock().expect("player cmds mutex poisoned");
        if let Some(cmd) = q.pop_front() {
            return Some(cmd);
        }
        let is_playing = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .state
            == PlayerPlaybackState::Playing;
        if active.is_some() && is_playing {
            return None;
        }
        if let Some(deadline) = grace_deadline {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let _ = shared
                .wake
                .wait_timeout(q, deadline.saturating_duration_since(now));
            return None;
        }
        let _guard = shared
            .wake
            .wait(q)
            .expect("player wake condvar mutex poisoned");
    }
}

fn finish_shutdown(shared: &Shared, owner: &Owners, active: &mut Option<Active>) {
    clear_active(shared, active);
    if let Err(error) = owner.output.release_all() {
        shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .error = Some(error);
    }
    set_idle(shared);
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
    let mut topo = topology::TopologyState::new();
    let mut last_tick = Instant::now();
    loop {
        while let Some(cmd) = next_command(&shared, &active, topo.next_grace_deadline()) {
            if matches!(cmd.command, Cmd::DevicesChanged) {
                topology::reconcile_devices_changed(&shared, &owner, &mut active, &mut topo);
                continue;
            }
            shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned")
                .command_id = cmd.id;
            if matches!(cmd.command, Cmd::Shutdown) {
                topo.cancel_grace_and_reset_disconnected_bluetooth(&shared);
                finish_shutdown(&shared, &owner, &mut active);
                return;
            }
            handle_cmd(
                &shared,
                &owner,
                &mut active,
                &mut topo,
                cmd.command,
                &mut last_tick,
            );
        }
        if topo.grace_expired() {
            topology::handle_grace_expired(&shared, &owner, &mut active, &mut topo);
            continue;
        }
        {
            let queued = shared.cmds.lock().expect("player cmds mutex poisoned");
            if !queued.is_empty() {
                continue;
            }
            shared.control.arm();
        }
        owner.decoder.thread().unpark();
        if let Some(cur) = active.as_ref() {
            cur.opened.sink.wake();
        }
        step_audio(&shared, &owner, &mut active, &mut topo, &mut last_tick);
        let queued = shared.cmds.lock().expect("player cmds mutex poisoned");
        if queued.is_empty() {
            let wait = topo
                .next_grace_deadline()
                .map_or(std::time::Duration::from_millis(25), |d| {
                    d.saturating_duration_since(Instant::now())
                });
            let _ = shared.wake.wait_timeout(queued, wait);
        }
    }
}
