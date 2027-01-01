//! Deduplicated player transition notices for fallback, disconnect, and reconnect events.

use crate::player::dto::{
    AudioDeviceDto, AudioTransportKind, OutputAccess, PlayerEvent, PlayerNotice, PlayerNoticeKind,
    SignalPathDto, SignalPathMode,
};
use crate::player::{Shared, emit_event};

pub(super) enum OpenNoticePolicy {
    Standard,
    PinnedFallback,
    PinnedResetToDefault {
        pinned_id: String,
        device_name: Option<String>,
    },
    PinnedReconnected {
        pinned_id: String,
        device_name: String,
    },
}

#[derive(Default)]
pub(super) struct NoticeTracker {
    seq: u64,
    last_fallback_key: Option<String>,
    notified_absent_pinned_id: Option<String>,
}

impl NoticeTracker {
    fn next_id(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    pub(super) fn reset_pinned_fallback(&mut self) {
        self.notified_absent_pinned_id = None;
    }

    pub(super) fn should_notify_pinned_fallback(&self, pinned_id: &str) -> bool {
        self.notified_absent_pinned_id.as_deref() != Some(pinned_id)
    }

    pub(super) fn emit_open_notices(
        &mut self,
        shared: &Shared,
        opened_path: &SignalPathDto,
        devices: &[AudioDeviceDto],
        playing: bool,
        policy: OpenNoticePolicy,
    ) {
        if !playing {
            return;
        }
        let (bit_perfect_requested, pinned_id, device_name) = {
            let g = shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            (
                g.bit_perfect_requested,
                g.device.clone(),
                g.device_name.clone(),
            )
        };
        if opened_path
            .session
            .as_ref()
            .is_some_and(|s| s.access == OutputAccess::Exclusive)
        {
            self.last_fallback_key = None;
            match policy {
                OpenNoticePolicy::PinnedReconnected {
                    pinned_id,
                    device_name,
                } => {
                    self.notified_absent_pinned_id = None;
                    self.emit_pinned_reconnected(shared, &pinned_id, &device_name);
                }
                OpenNoticePolicy::PinnedFallback => {
                    self.notified_absent_pinned_id = pinned_id.clone();
                    self.emit_pinned_fallback(
                        shared,
                        pinned_id.as_deref(),
                        device_name.as_deref(),
                        false,
                        false,
                        String::new(),
                    );
                }
                OpenNoticePolicy::PinnedResetToDefault {
                    pinned_id,
                    device_name,
                } => {
                    self.notified_absent_pinned_id = None;
                    self.emit_pinned_fallback(
                        shared,
                        Some(&pinned_id),
                        device_name.as_deref(),
                        true,
                        false,
                        String::new(),
                    );
                }
                OpenNoticePolicy::Standard => {
                    if opened_path
                        .session
                        .as_ref()
                        .is_some_and(|s| !s.fallback_to_system_default)
                    {
                        self.notified_absent_pinned_id = None;
                    }
                }
            }
            return;
        }
        let effective_id = opened_path
            .session
            .as_ref()
            .and_then(|s| s.device_id.as_deref())
            .unwrap_or("default");
        let fallback_key = format!(
            "fallback_shared:{effective_id}:{}",
            device_tag(devices, effective_id)
        );
        let shared_fallback =
            bit_perfect_requested && opened_path.mode == SignalPathMode::FallbackShared;
        match policy {
            OpenNoticePolicy::PinnedReconnected {
                pinned_id,
                device_name,
            } => {
                self.notified_absent_pinned_id = None;
                if shared_fallback {
                    self.last_fallback_key = Some(fallback_key);
                }
                self.emit_pinned_reconnected(shared, &pinned_id, &device_name);
            }
            OpenNoticePolicy::PinnedFallback => {
                self.notified_absent_pinned_id = pinned_id.clone();
                self.emit_pinned_fallback(
                    shared,
                    pinned_id.as_deref(),
                    device_name.as_deref(),
                    false,
                    shared_fallback,
                    fallback_key,
                );
            }
            OpenNoticePolicy::PinnedResetToDefault {
                pinned_id,
                device_name,
            } => {
                self.notified_absent_pinned_id = None;
                self.emit_pinned_fallback(
                    shared,
                    Some(&pinned_id),
                    device_name.as_deref(),
                    true,
                    shared_fallback,
                    fallback_key,
                );
            }
            OpenNoticePolicy::Standard if shared_fallback => {
                if opened_path
                    .session
                    .as_ref()
                    .is_some_and(|s| !s.fallback_to_system_default)
                {
                    self.notified_absent_pinned_id = None;
                }
                self.emit_shared_fallback(shared, opened_path, fallback_key);
            }
            OpenNoticePolicy::Standard => {
                if opened_path
                    .session
                    .as_ref()
                    .is_some_and(|s| !s.fallback_to_system_default)
                {
                    self.notified_absent_pinned_id = None;
                }
            }
        }
    }

    fn emit_pinned_fallback(
        &mut self,
        shared: &Shared,
        pinned_id: Option<&str>,
        device_name: Option<&str>,
        reset_to_default: bool,
        shared_fallback: bool,
        fallback_key: String,
    ) {
        let pinned_label = device_name.unwrap_or("Pinned device");
        let verb = if reset_to_default {
            "Switched audio output to"
        } else {
            "Playing on"
        };
        let message = if shared_fallback {
            self.last_fallback_key = Some(fallback_key);
            format!("{pinned_label} disconnected. {verb} System default in shared mode.")
        } else {
            format!("{pinned_label} disconnected. {verb} System default.")
        };
        let id = self.next_id();
        let dedupe_key = format!("pinned_disconnected:{}", pinned_id.unwrap_or("unknown"));
        emit_event(
            shared,
            PlayerEvent::Notice(PlayerNotice {
                id,
                kind: PlayerNoticeKind::PinnedDisconnectedToDefault,
                dedupe_key,
                message,
            }),
        );
    }

    fn emit_shared_fallback(
        &mut self,
        shared: &Shared,
        opened_path: &SignalPathDto,
        fallback_key: String,
    ) {
        if self.last_fallback_key.as_deref() == Some(fallback_key.as_str()) {
            return;
        }
        let message = opened_path
            .fallback_reason
            .clone()
            .unwrap_or_else(|| "Playing in shared mode.".into());
        let id = self.next_id();
        self.last_fallback_key = Some(fallback_key.clone());
        emit_event(
            shared,
            PlayerEvent::Notice(PlayerNotice {
                id,
                kind: PlayerNoticeKind::FallbackShared,
                dedupe_key: fallback_key,
                message,
            }),
        );
    }

    fn emit_pinned_reconnected(&mut self, shared: &Shared, pinned_id: &str, device_name: &str) {
        let id = self.next_id();
        emit_event(
            shared,
            PlayerEvent::Notice(PlayerNotice {
                id,
                kind: PlayerNoticeKind::PinnedReconnected,
                dedupe_key: format!("pinned_reconnected:{pinned_id}:{id}"),
                message: format!("Reconnected to {device_name}. Switched audio output back."),
            }),
        );
    }
}

fn device_tag(devices: &[AudioDeviceDto], device_id: &str) -> String {
    let Some(dev) = devices.iter().find(|d| d.id == device_id) else {
        return "unknown".into();
    };
    if dev.transport_kind == AudioTransportKind::Bluetooth
        && let Some(codec) = dev.bluetooth_codec
    {
        return format!("bt_{codec:?}").to_ascii_lowercase();
    }
    format!("{:?}", dev.transport_kind).to_ascii_lowercase()
}
