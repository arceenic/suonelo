use super::dto::{
    AudioTransportKind, PlayerCheckpoint, PlayerEvent, PlayerGainAck, PlayerSnapshot,
};
use super::error::PlayerError;
use super::{Cmd, Player, emit_event};
use crate::app::App;
use crate::error::Result;
use crate::storage::SettingsPatch;
use std::sync::atomic::Ordering;

impl Player {
    pub(crate) fn suspend(&self) -> Result<PlayerSnapshot> {
        self.shared.suspended.store(true, Ordering::Release);
        self.shared.desired_playing.store(false, Ordering::Release);
        self.dispatch(|reply| Cmd::Suspend { reply })
    }

    /// Wake never creates an output or changes the saved source frame.
    pub(crate) fn wake(&self) {
        self.shared.suspended.store(false, Ordering::Release);
        if self.shared.backend.reports_device_topology() {
            let active_watcher = self
                .shared
                .watcher
                .lock()
                .expect("player watcher mutex poisoned")
                .is_some();
            let active_worker = self
                .shared
                .worker
                .lock()
                .expect("player worker mutex poisoned")
                .is_some();
            if active_watcher || active_worker {
                super::enqueue_devices_changed(&self.shared);
            }
        }
    }

    pub fn toggle_pause(&self) -> Result<PlayerSnapshot> {
        self.dispatch(|reply| Cmd::TogglePause { reply })
    }

    pub fn seek(&self, position_ms: u64) -> Result<PlayerSnapshot> {
        self.dispatch(|reply| Cmd::Seek { position_ms, reply })
    }

    pub fn next(&self) -> Result<PlayerSnapshot> {
        self.dispatch(|reply| Cmd::Step { delta: 1, reply })
    }

    pub fn stop(&self) -> Result<PlayerSnapshot> {
        self.dispatch(|reply| Cmd::Stop { reply })
    }

    pub fn stop_if_active(&self) {
        let active = self
            .shared
            .worker
            .lock()
            .expect("player worker mutex poisoned")
            .is_some();
        if active {
            let _ = self.stop();
        }
    }

    /// Source position comes from content presentation; unknown sinks remain explicit.
    pub fn checkpoint(&self) -> PlayerCheckpoint {
        let g = self
            .shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        g.checkpoint()
    }

    pub fn previous(&self) -> Result<PlayerSnapshot> {
        let pos = self.checkpoint().position_ms;
        let idx = self
            .shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .index;
        if pos >= 3_000 || idx == 0 {
            self.seek(0)
        } else {
            self.dispatch(|reply| Cmd::Step { delta: -1, reply })
        }
    }

    pub fn set_volume_with_persist(
        &self,
        app: Option<&App>,
        volume: f32,
        persist: bool,
    ) -> Result<PlayerSnapshot> {
        let (ack, hardware_volume) = self.apply_volume(volume)?;
        if persist
            && !hardware_volume
            && let Some(app) = app
        {
            persist_settings(app, None, None, None, None, Some(ack.volume))?;
        }
        let snap = self
            .shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .publish();
        if persist {
            emit_event(&self.shared, PlayerEvent::Snapshot(Box::new(snap.clone())));
        }
        Ok(snap)
    }

    pub fn set_transient_volume(&self, volume: f32) -> Result<PlayerGainAck> {
        self.apply_volume(volume).map(|(ack, _)| ack)
    }

    fn apply_volume(&self, volume: f32) -> Result<(PlayerGainAck, bool)> {
        if !volume.is_finite() {
            return Err(PlayerError::Invalid("Enter a finite volume level.").into());
        }
        let clamped = volume.clamp(0.0, 1.0);
        // One lock binds callback and policy, and serializes it against session install/retirement.
        // Never hold the snapshot lock while calling a backend volume control.
        let (session_id, effective_gain, hardware_volume) = {
            let live = self
                .shared
                .live_volume
                .lock()
                .expect("player live volume mutex poisoned");
            let hardware_volume = live.as_ref().is_some_and(|s| s.hardware_volume_control);
            if !hardware_volume {
                self.shared
                    .volume_bits
                    .store(clamped.to_bits(), Ordering::Release);
            }
            let effective = if hardware_volume {
                clamped
            } else if live.as_ref().is_some_and(|s| s.unity_gain) {
                1.0
            } else {
                clamped
            };
            if let Some(apply) = live.as_ref().and_then(|s| s.control.as_ref()) {
                apply(effective);
            }
            (
                live.as_ref().and_then(|s| s.session_id),
                effective,
                hardware_volume,
            )
        };
        let ack = {
            let mut g = self
                .shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.volume = clamped;
            PlayerGainAck {
                generation: g.generation,
                track: g.track,
                session_id,
                volume: clamped,
                effective_gain,
            }
        };
        Ok((ack, hardware_volume))
    }

    pub fn set_output(
        &self,
        app: Option<&App>,
        device: Option<String>,
        bit_perfect: bool,
    ) -> Result<PlayerSnapshot> {
        let normalized = device.and_then(|d| {
            let t = d.trim();
            (!t.is_empty()).then(|| t.to_owned())
        });
        let (device_name, device_transport) = self.resolve_device_info(app, normalized.as_deref());
        if let Some(app) = app {
            persist_settings(
                app,
                Some(normalized.clone().unwrap_or_default()),
                device_name.clone(),
                device_transport,
                Some(bit_perfect),
                None,
            )?;
        }
        self.dispatch(|reply| Cmd::SetOutput {
            device: normalized,
            device_name,
            device_transport,
            bit_perfect,
            reply,
        })
    }

    fn resolve_device_info(
        &self,
        app: Option<&App>,
        device_id: Option<&str>,
    ) -> (Option<String>, Option<AudioTransportKind>) {
        let Some(target_id) = device_id else {
            return (None, None);
        };
        if self.shared.backend.reports_device_topology()
            && let Ok(devices) = self.shared.backend.list_devices()
            && let Some(found) = devices.into_iter().find(|d| d.id == target_id)
        {
            return (Some(found.name), Some(found.transport_kind));
        }
        let from_snap = {
            let g = self
                .shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            if g.device.as_deref() == Some(target_id) {
                (g.device_name.clone(), g.pinned_device_transport)
            } else {
                (None, None)
            }
        };
        if from_snap.0.is_some() || from_snap.1.is_some() {
            return from_snap;
        }
        app.map_or((None, None), |app| {
            let st = app.state();
            if st.settings.audio_output_device.as_deref() == Some(target_id) {
                (
                    st.settings.audio_output_device_name.clone(),
                    st.settings.audio_output_device_transport,
                )
            } else {
                (None, None)
            }
        })
    }
}

pub(crate) fn clear_persisted_pinned_device(app: &App, expected_device_id: &str) -> Result<()> {
    let mut state = app.state();
    // Allow flushing a pending Bluetooth disconnect reset during graceful shutdown while storage
    // is still mounted (`state.closing` is set before `App::shutdown` stops the audio worker).
    if !matches!(
        state.readiness,
        crate::data_folder::StorageReadiness::Ready { .. }
    ) {
        return Ok(());
    }
    if state.settings.audio_output_device.as_deref() != Some(expected_device_id) {
        return Ok(());
    }
    let mut patch = SettingsPatch::default();
    patch.audio_output_device = Some(String::new());
    let next = state.settings.apply(&app.root, patch)?;
    app.storage.save_settings(&next)?;
    if app
        .debug_log
        .allows(crate::debug_log::DebugLogVerbosity::Minimal)
    {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "audioOutputDevice".to_owned(),
            serde_json::Value::String(format!("{expected_device_id} -> system")),
        );
        app.debug_log.record(
            crate::debug_log::LogStatus::Info,
            crate::debug_log::LogCategory::Settings,
            crate::debug_log::DebugLogVerbosity::Minimal,
            "Audio output reset to system default",
            None,
            Some(fields),
        );
    }
    state.settings = next;
    Ok(())
}

pub(crate) fn sync_persisted_pinned_metadata(
    app: &App,
    expected_device_id: &str,
    device_name: &str,
    device_transport: AudioTransportKind,
) -> Result<()> {
    let mut state = app.state();
    if state.closing
        || !matches!(
            state.readiness,
            crate::data_folder::StorageReadiness::Ready { .. }
        )
    {
        return Ok(());
    }
    if state.settings.audio_output_device.as_deref() != Some(expected_device_id) {
        return Ok(());
    }
    let trimmed_name = device_name.trim();
    let desired_name = (!trimmed_name.is_empty()).then_some(trimmed_name);
    if state.settings.audio_output_device_name.as_deref() == desired_name
        && state.settings.audio_output_device_transport == Some(device_transport)
    {
        return Ok(());
    }
    let mut patch = SettingsPatch::default();
    if let Some(name) = desired_name {
        patch.audio_output_device_name = Some(name.to_owned());
    }
    patch.audio_output_device_transport = Some(device_transport);
    let next = state.settings.apply(&app.root, patch)?;
    app.storage.save_settings(&next)?;
    state.settings = next;
    Ok(())
}

fn persist_settings(
    app: &App,
    device: Option<String>,
    device_name: Option<String>,
    device_transport: Option<AudioTransportKind>,
    bit_perfect: Option<bool>,
    volume: Option<f32>,
) -> Result<()> {
    let mut patch = SettingsPatch::default();
    patch.audio_output_device = device;
    patch.audio_output_device_name = device_name;
    patch.audio_output_device_transport = device_transport;
    patch.bit_perfect_mode = bit_perfect;
    patch.player_volume = volume;
    let mut state = app.state();
    state.ensure_open()?;
    let log_change = volume.is_none()
        && app
            .debug_log
            .allows(crate::debug_log::DebugLogVerbosity::Minimal);
    let prev = log_change.then(|| {
        (
            state.settings.audio_output_device.clone(),
            state.settings.audio_output_device_name.clone(),
            state.settings.bit_perfect_mode,
        )
    });
    let next = state.settings.apply(&app.root, patch)?;
    app.storage.save_settings(&next)?;
    if let Some((old_dev, old_name, old_bp)) = prev {
        let mut fields = serde_json::Map::new();
        if old_dev != next.audio_output_device {
            fields.insert(
                "audioOutputDevice".to_owned(),
                serde_json::Value::String(format!(
                    "{} -> {}",
                    old_dev.as_deref().unwrap_or("system"),
                    next.audio_output_device.as_deref().unwrap_or("system")
                )),
            );
        }
        if old_name != next.audio_output_device_name {
            fields.insert(
                "audioOutputDeviceName".to_owned(),
                serde_json::Value::String(format!(
                    "{} -> {}",
                    old_name.as_deref().unwrap_or("none"),
                    next.audio_output_device_name.as_deref().unwrap_or("none")
                )),
            );
        }
        if old_bp != next.bit_perfect_mode {
            fields.insert(
                "bitPerfectMode".to_owned(),
                serde_json::Value::String(format!("{old_bp} -> {}", next.bit_perfect_mode)),
            );
        }
        if !fields.is_empty() {
            app.debug_log.record(
                crate::debug_log::LogStatus::Info,
                crate::debug_log::LogCategory::Settings,
                crate::debug_log::DebugLogVerbosity::Minimal,
                "Audio output setting changed",
                None,
                Some(fields),
            );
        }
    }
    state.settings = next;
    Ok(())
}

#[cfg(test)]
mod test_api {
    use super::Player;
    use crate::app::App;
    use crate::error::Result;
    use crate::player::dto::PlayerSnapshot;

    impl Player {
        pub fn set_volume(&self, app: Option<&App>, volume: f32) -> Result<PlayerSnapshot> {
            self.set_volume_with_persist(app, volume, true)
        }
    }
}
