//! Output topology reconciliation, pinned-device grace window, and HFP recovery budget.

use super::notices::OpenNoticePolicy;
use super::session::{OpenTarget, SourceOrigin, open_and_set};
use super::state::quiesce_active;
pub(super) use super::topology_model::{
    PendingPinnedFallback, ResolvedTarget, TopologyState, clear_pinned_bluetooth,
    resolve_target_device, should_reset_pin_on_disconnect,
};
use super::{Active, Owners, clear_active, set_output_issue, update_checkpoint};
use crate::player::dto::{AudioDeviceDto, OutputAccess, PlayerEvent, PlayerPlaybackState};
use crate::player::{Shared, emit_event};
use std::sync::atomic::Ordering;
use std::time::Instant;

fn report_no_devices_available(shared: &Shared) {
    log_topo(
        shared,
        crate::debug_log::LogStatus::Error,
        crate::debug_log::DebugLogVerbosity::Minimal,
        "No audio output device available",
        None,
    );
    set_output_issue(shared, "No audio output device available.".into());
}

fn snapshot_device_state(shared: &Shared) -> (PlayerPlaybackState, Option<String>, bool, bool) {
    let g = shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned");
    (
        g.state,
        g.device.clone(),
        g.pinned_device_absent,
        g.bit_perfect_requested,
    )
}

fn refresh_pinned_metadata(shared: &Shared, devices: &[AudioDeviceDto]) -> bool {
    let (name_changed, sync_info) = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let Some(pinned_id) = g.device.as_deref() else {
            return false;
        };
        let Some(found) = devices.iter().find(|d| d.id == pinned_id) else {
            return false;
        };
        let name_changed = g.device_name.as_deref() != Some(found.name.as_str());
        let transport_changed = g.pinned_device_transport != Some(found.transport_kind);
        g.pinned_device_transport = Some(found.transport_kind);
        if name_changed {
            g.device_name = Some(found.name.clone());
        }
        let sync = (name_changed || transport_changed)
            .then(|| (found.id.clone(), found.name.clone(), found.transport_kind));
        (name_changed, sync)
    };
    if let Some((id, name, transport)) = sync_info {
        crate::player::notify_pin_metadata_synced(shared, &id, &name, transport);
    }
    name_changed
}

fn enter_grace_window(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    pinned_id: String,
) {
    let _ = quiesce_active(shared, owner, active.as_ref());
    update_checkpoint(shared, active.as_mut());
    let (checkpoint, track, index, bit_perfect, transport_kind) = {
        let g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        (
            g.checkpoint(),
            g.queue.get(g.index).cloned(),
            g.index,
            g.bit_perfect_requested,
            g.pinned_device_transport,
        )
    };
    shared.desired_playing.store(false, Ordering::Release);
    clear_active(shared, active);
    let Some(track) = track else {
        return;
    };
    let snap = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.state = PlayerPlaybackState::Paused;
        g.pinned_device_reconnecting = true;
        g.error = None;
        g.publish()
    };
    emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    log_topo(
        shared,
        crate::debug_log::LogStatus::Warning,
        crate::debug_log::DebugLogVerbosity::Standard,
        "Pinned output disconnected; waiting for reconnect",
        Some(format!(
            "Pinned device '{pinned_id}' disconnected; starting grace window."
        )),
    );
    topo.pending_grace = Some(PendingPinnedFallback {
        pinned_id,
        transport_kind,
        deadline: Instant::now() + shared.pinned_disconnect_grace,
        checkpoint,
        track,
        index,
        bit_perfect,
    });
}

fn handoff_active(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    device: Option<String>,
    policy: OpenNoticePolicy,
) {
    let _ = quiesce_active(shared, owner, active.as_ref());
    update_checkpoint(shared, active.as_mut());
    let (checkpoint, track, index, bit_perfect) = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let checkpoint = g.checkpoint();
        g.generation = super::advance_generation(shared);
        (
            checkpoint,
            g.queue.get(g.index).cloned(),
            g.index,
            g.bit_perfect_requested,
        )
    };
    clear_active(shared, active);
    let Some(track) = track else { return };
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
            playing: true,
            is_fresh_start: false,
        },
        policy,
    );
}

fn needs_reopen(
    active: &Active,
    target: &AudioDeviceDto,
    bit_perfect_requested: bool,
    last_observed: Option<&(String, bool)>,
) -> bool {
    let Some(session) = active.opened.signal_path.session.as_ref() else {
        return true;
    };
    if session.device_id.as_deref() != Some(target.id.as_str()) {
        return true;
    }
    if session.access == OutputAccess::Exclusive && !target.supports_exclusive {
        return true;
    }
    // Reopen Shared -> Exclusive only on a real capability upgrade (`false -> true`), avoiding
    // loops when a track exceeds the device's lossless ceiling or hits hog contention.
    let upgraded = last_observed
        .is_some_and(|(id, was_exclusive)| id == &target.id && !was_exclusive)
        && target.supports_exclusive;
    session.access == OutputAccess::Shared && bit_perfect_requested && upgraded
}

fn reconcile_while_grace(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    devices: &[AudioDeviceDto],
) {
    let Some(pending) = topo.pending_grace.as_ref() else {
        return;
    };
    if !devices.iter().any(|d| d.id == pending.pinned_id) {
        return;
    }
    let Some(pending) = topo.pending_grace.take() else {
        return;
    };
    let found = devices
        .iter()
        .find(|d| d.id == pending.pinned_id)
        .map(|d| (d.name.clone(), d.transport_kind));
    {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.pinned_device_reconnecting = false;
        g.pinned_device_absent = false;
        if let Some((name, transport)) = found {
            g.device_name = Some(name);
            g.pinned_device_transport = Some(transport);
        }
    }
    let pinned_id = pending.pinned_id.clone();
    reopen_pending(
        shared,
        owner,
        active,
        topo,
        pending,
        Some(pinned_id),
        OpenNoticePolicy::Standard,
    );
}

fn reopen_pending(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    pending: PendingPinnedFallback,
    device: Option<String>,
    policy: OpenNoticePolicy,
) {
    open_and_set(
        shared,
        owner,
        active,
        topo,
        OpenTarget {
            track: &pending.track,
            index: pending.index,
            device,
            bit_perfect: pending.bit_perfect,
            origin: SourceOrigin::checkpoint(&pending.checkpoint),
            playing: true,
            is_fresh_start: false,
        },
        policy,
    );
}

fn reconcile_while_inactive(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    devices: &[AudioDeviceDto],
    name_changed: bool,
) {
    let (requested, pinned_transport, was_absent, active_dev_id) = {
        let g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let active_id = active
            .as_ref()
            .and_then(|cur| cur.opened.signal_path.session.as_ref())
            .and_then(|s| s.device_id.clone());
        (
            g.device.clone(),
            g.pinned_device_transport,
            g.pinned_device_absent,
            active_id,
        )
    };
    let next_absent = requested
        .as_deref()
        .is_some_and(|id| !devices.iter().any(|d| d.id == id));
    if next_absent
        && should_reset_pin_on_disconnect(pinned_transport)
        && let Some(pinned_id) = requested
    {
        if active.is_some() {
            let _ = quiesce_active(shared, owner, active.as_ref());
            clear_active(shared, active);
        }
        topo.notices.reset_pinned_fallback();
        let _ = clear_pinned_bluetooth(shared, &pinned_id, true);
        return;
    }
    let resolved_id = match resolve_target_device(requested.as_deref(), devices) {
        ResolvedTarget::Direct(d) => Some(d.id.as_str()),
        ResolvedTarget::PinnedFallbackToDefault { default_device, .. } => {
            Some(default_device.id.as_str())
        }
        ResolvedTarget::NoneAvailable => None,
    };
    if active.is_some() && active_dev_id.as_deref() != resolved_id {
        let _ = quiesce_active(shared, owner, active.as_ref());
        clear_active(shared, active);
    }
    if name_changed || was_absent != next_absent {
        let snap = {
            let mut g = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.pinned_device_absent = next_absent;
            g.publish()
        };
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    }
}

fn reconcile_playing(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    devices: &[AudioDeviceDto],
) {
    let (_, requested, was_absent, bit_perfect_requested) = snapshot_device_state(shared);
    let last_obs = topo.last_observed_exclusive.as_ref();
    match resolve_target_device(requested.as_deref(), devices) {
        ResolvedTarget::PinnedFallbackToDefault { pinned_id, .. } if !was_absent => {
            enter_grace_window(shared, owner, active, topo, pinned_id.to_owned())
        }
        ResolvedTarget::PinnedFallbackToDefault { default_device, .. } => {
            if active.as_ref().is_some_and(|cur| {
                needs_reopen(cur, default_device, bit_perfect_requested, last_obs)
            }) {
                handoff_active(
                    shared,
                    owner,
                    active,
                    topo,
                    requested,
                    OpenNoticePolicy::Standard,
                );
            }
        }
        ResolvedTarget::Direct(target_dev) if was_absent => {
            let name = target_dev.name.clone();
            let pinned_id = requested.clone().unwrap_or_else(|| target_dev.id.clone());
            let policy = OpenNoticePolicy::PinnedReconnected {
                pinned_id,
                device_name: name.clone(),
            };
            log_topo(
                shared,
                crate::debug_log::LogStatus::Warning,
                crate::debug_log::DebugLogVerbosity::Standard,
                "Pinned output reconnected",
                Some(format!("Switching playback back to '{name}'.")),
            );
            handoff_active(shared, owner, active, topo, requested, policy);
        }
        ResolvedTarget::Direct(target_dev) => {
            if active
                .as_ref()
                .is_some_and(|cur| needs_reopen(cur, target_dev, bit_perfect_requested, last_obs))
            {
                handoff_active(
                    shared,
                    owner,
                    active,
                    topo,
                    requested,
                    OpenNoticePolicy::Standard,
                );
            }
        }
        ResolvedTarget::NoneAvailable => {
            if let Some(pinned_id) = requested.filter(|_| !was_absent) {
                enter_grace_window(shared, owner, active, topo, pinned_id);
            } else {
                let _ = quiesce_active(shared, owner, active.as_ref());
                update_checkpoint(shared, active.as_mut());
                clear_active(shared, active);
                set_output_issue(shared, "No audio output device available.".into());
            }
        }
    }
}

pub(super) fn reconcile_devices_changed(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
) {
    if !shared.backend.reports_device_topology() {
        return;
    }
    let Ok(devices) = shared.backend.list_devices() else {
        return;
    };
    emit_event(shared, PlayerEvent::DevicesChanged(devices.clone()));
    let name_changed = refresh_pinned_metadata(shared, &devices);
    if topo.pending_grace.is_some() {
        reconcile_while_grace(shared, owner, active, topo, &devices);
        return;
    }
    let (state, ..) = snapshot_device_state(shared);
    if active.is_none() || state != PlayerPlaybackState::Playing {
        reconcile_while_inactive(shared, owner, active, topo, &devices, name_changed);
        return;
    }
    reconcile_playing(shared, owner, active, topo, &devices);
}

pub(super) fn handle_grace_expired(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
) {
    let Some(pending) = topo.pending_grace.take() else {
        return;
    };
    shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .pinned_device_reconnecting = false;
    let Ok(devices) = shared.backend.list_devices() else {
        set_output_issue(shared, "Failed to refresh audio output devices.".into());
        return;
    };
    emit_event(shared, PlayerEvent::DevicesChanged(devices.clone()));
    if let Some(found) = devices.iter().find(|d| d.id == pending.pinned_id) {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.pinned_device_absent = false;
        g.device_name = Some(found.name.clone());
        g.pinned_device_transport = Some(found.transport_kind);
        drop(g);
        let pinned_id = pending.pinned_id.clone();
        reopen_pending(
            shared,
            owner,
            active,
            topo,
            pending,
            Some(pinned_id),
            OpenNoticePolicy::Standard,
        );
        return;
    }
    if should_reset_pin_on_disconnect(pending.transport_kind) {
        let disconnected_name = clear_pinned_bluetooth(shared, &pending.pinned_id, false);
        if devices.is_empty() {
            report_no_devices_available(shared);
            return;
        }
        log_topo(
            shared,
            crate::debug_log::LogStatus::Warning,
            crate::debug_log::DebugLogVerbosity::Standard,
            "Pinned Bluetooth output disconnected; reset to system default",
            Some(format!(
                "Pinned Bluetooth device '{}' did not reconnect in time; reset to System default.",
                pending.pinned_id
            )),
        );
        let pinned_id = pending.pinned_id.clone();
        reopen_pending(
            shared,
            owner,
            active,
            topo,
            pending,
            None,
            OpenNoticePolicy::PinnedResetToDefault {
                pinned_id,
                device_name: disconnected_name,
            },
        );
        return;
    }
    shared
        .snapshot
        .lock()
        .expect("player snapshot mutex poisoned")
        .pinned_device_absent = true;
    if devices.is_empty() {
        report_no_devices_available(shared);
        return;
    }
    log_topo(
        shared,
        crate::debug_log::LogStatus::Warning,
        crate::debug_log::DebugLogVerbosity::Standard,
        "Pinned output fell back to system default",
        Some(format!(
            "Pinned device '{}' did not reconnect in time.",
            pending.pinned_id
        )),
    );
    let pinned_id = pending.pinned_id.clone();
    reopen_pending(
        shared,
        owner,
        active,
        topo,
        pending,
        Some(pinned_id),
        OpenNoticePolicy::PinnedFallback,
    );
}

pub(super) fn handle_sink_fault(
    shared: &Shared,
    owner: &Owners,
    active: &mut Option<Active>,
    topo: &mut TopologyState,
    error: String,
) {
    update_checkpoint(shared, active.as_mut());
    if shared.backend.reports_device_topology()
        && let Ok(devices) = shared.backend.list_devices()
    {
        let (_, pinned, was_absent, _) = snapshot_device_state(shared);
        if let Some(pinned_id) = pinned
            && !was_absent
            && !devices.iter().any(|d| d.id == pinned_id)
        {
            emit_event(shared, PlayerEvent::DevicesChanged(devices));
            enter_grace_window(shared, owner, active, topo, pinned_id);
            return;
        }
    }
    if !topo.recovery.try_consume(shared.recovery_cooldown) {
        log_topo(
            shared,
            crate::debug_log::LogStatus::Error,
            crate::debug_log::DebugLogVerbosity::Minimal,
            "Audio output recovery exhausted",
            Some(error.clone()),
        );
        clear_active(shared, active);
        set_output_issue(shared, error);
        return;
    }
    log_topo(
        shared,
        crate::debug_log::LogStatus::Warning,
        crate::debug_log::DebugLogVerbosity::Standard,
        "Recovering audio output after sink fault",
        Some(error),
    );
    let (_, device, _, _) = snapshot_device_state(shared);
    handoff_active(
        shared,
        owner,
        active,
        topo,
        device,
        OpenNoticePolicy::Standard,
    );
}

fn log_topo(
    shared: &Shared,
    status: crate::debug_log::LogStatus,
    verbosity: crate::debug_log::DebugLogVerbosity,
    action: &str,
    summary: Option<String>,
) {
    super::log::log_output_event(&shared.debug_log, status, verbosity, action, summary);
}
