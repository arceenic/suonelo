//! Resolved device targets, pinned disconnect grace state, and HFP recovery budget.

use super::notices::NoticeTracker;
use crate::player::dto::{
    AudioDeviceDto, AudioTransportKind, LocalTrackEntry, PlayerCheckpoint, PlayerEvent,
};
use crate::player::{Shared, emit_event, notify_pin_cleared};
use std::time::{Duration, Instant};

const MAX_RAPID_RECOVERIES: u8 = 1;

pub(super) enum ResolvedTarget<'a> {
    Direct(&'a AudioDeviceDto),
    PinnedFallbackToDefault {
        pinned_id: &'a str,
        default_device: &'a AudioDeviceDto,
    },
    NoneAvailable,
}

/// Resolve the effective output device from the user's optional pinned ID and current list.
pub(super) fn resolve_target_device<'a>(
    requested_device: Option<&'a str>,
    devices: &'a [AudioDeviceDto],
) -> ResolvedTarget<'a> {
    let default_dev = devices.iter().find(|d| d.is_default).or(devices.first());
    match requested_device.filter(|id| !id.is_empty()) {
        Some(pinned_id) => {
            if let Some(found) = devices.iter().find(|d| d.id == pinned_id) {
                ResolvedTarget::Direct(found)
            } else if let Some(default_device) = default_dev {
                ResolvedTarget::PinnedFallbackToDefault {
                    pinned_id,
                    default_device,
                }
            } else {
                ResolvedTarget::NoneAvailable
            }
        }
        None => default_dev.map_or(ResolvedTarget::NoneAvailable, ResolvedTarget::Direct),
    }
}

/// Bluetooth devices reset the pinned preference back to System default on disconnect,
/// whereas wired DACs stay pinned so playback auto-reconnects when plugged back in.
pub(in crate::player) fn should_reset_pin_on_disconnect(
    transport_kind: Option<AudioTransportKind>,
) -> bool {
    transport_kind == Some(AudioTransportKind::Bluetooth)
}

/// Clears a disconnected Bluetooth pin from snapshot state and notifies persistence out-of-lock.
/// Returns the cleared device's friendly name (if known) for disconnect notices.
pub(super) fn clear_pinned_bluetooth(
    shared: &Shared,
    pinned_id: &str,
    emit: bool,
) -> Option<String> {
    let (prev_name, snap) = {
        let mut g = shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let prev_name = g.device_name.take();
        g.device = None;
        g.pinned_device_transport = None;
        g.pinned_device_absent = false;
        g.pinned_device_reconnecting = false;
        g.error = None;
        (prev_name, emit.then(|| g.publish()))
    };
    if let Some(snap) = snap {
        emit_event(shared, PlayerEvent::Snapshot(Box::new(snap)));
    }
    notify_pin_cleared(shared, pinned_id);
    prev_name
}

pub(super) struct PendingPinnedFallback {
    pub pinned_id: String,
    pub transport_kind: Option<AudioTransportKind>,
    pub deadline: Instant,
    pub checkpoint: PlayerCheckpoint,
    pub track: LocalTrackEntry,
    pub index: usize,
    pub bit_perfect: bool,
}

#[derive(Default)]
pub(super) struct RecoveryBudget {
    consecutive: u8,
    last_fault: Option<Instant>,
}

impl RecoveryBudget {
    pub(super) fn tick_healthy(&mut self, cooldown: Duration) {
        if self.consecutive > 0 && self.last_fault.is_some_and(|t| t.elapsed() >= cooldown) {
            self.consecutive = 0;
            self.last_fault = None;
        }
    }

    pub(super) fn try_consume(&mut self, cooldown: Duration) -> bool {
        self.tick_healthy(cooldown);
        if self.consecutive >= MAX_RAPID_RECOVERIES {
            return false;
        }
        self.consecutive += 1;
        self.last_fault = Some(Instant::now());
        true
    }

    pub(super) fn reset(&mut self) {
        self.consecutive = 0;
        self.last_fault = None;
    }
}

pub(super) struct TopologyState {
    pub pending_grace: Option<PendingPinnedFallback>,
    pub recovery: RecoveryBudget,
    pub notices: NoticeTracker,
    pub last_observed_exclusive: Option<(String, bool)>,
}

impl TopologyState {
    pub(super) fn new() -> Self {
        Self {
            pending_grace: None,
            recovery: RecoveryBudget::default(),
            notices: NoticeTracker::default(),
            last_observed_exclusive: None,
        }
    }

    pub(super) fn record_observed(&mut self, device_id: String, supports_exclusive: bool) {
        self.last_observed_exclusive = Some((device_id, supports_exclusive));
    }

    pub(super) fn next_grace_deadline(&self) -> Option<Instant> {
        self.pending_grace.as_ref().map(|p| p.deadline)
    }

    pub(super) fn grace_expired(&self) -> bool {
        self.pending_grace
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.deadline)
    }

    pub(super) fn cancel_grace(&mut self, shared: &Shared) {
        if self.pending_grace.take().is_some() {
            shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned")
                .pinned_device_reconnecting = false;
        }
    }

    pub(super) fn cancel_grace_and_reset_disconnected_bluetooth(&mut self, shared: &Shared) {
        let Some(pending) = self.pending_grace.take() else {
            return;
        };
        shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .pinned_device_reconnecting = false;
        if should_reset_pin_on_disconnect(pending.transport_kind) {
            let still_absent = !shared.backend.reports_device_topology()
                || shared
                    .backend
                    .list_devices()
                    .map_or(true, |devs| !devs.iter().any(|d| d.id == pending.pinned_id));
            if still_absent {
                let _ = clear_pinned_bluetooth(shared, &pending.pinned_id, false);
            }
        }
    }
}
