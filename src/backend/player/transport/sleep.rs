use super::{Active, Owners};
use crate::player::{
    Shared,
    dto::{PlayerEvent, PlayerPlaybackState},
    emit_event,
};
use std::sync::atomic::Ordering;

pub(super) fn suspend(shared: &Shared, owner: &Owners, active: &mut Option<Active>) {
    shared.desired_playing.store(false, Ordering::Release);
    let quiesce_error = super::state::quiesce_active(shared, owner, active.as_ref()).err();
    // Measure after stopping callbacks, before discarding the presentation ledger.
    let release_error = super::state::release_active(shared, active).err();
    // This barrier also closes an open superseded by sleep before it was installed.
    let barrier_error = owner.output.release_all().err();
    let snapshot = {
        let mut snapshot = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        if snapshot.track.is_some() {
            snapshot.state = PlayerPlaybackState::Paused;
        }
        snapshot.pinned_device_reconnecting = false;
        snapshot.error = quiesce_error
            .or(release_error)
            .or(barrier_error)
            .map(|error| format!("Output release during sleep: {error}"));
        snapshot.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snapshot)));
}
