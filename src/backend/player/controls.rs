use super::dto::{PlayerCheckpoint, PlayerEvent, PlayerGainAck, PlayerSnapshot};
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
        let ack = self.set_transient_volume(volume)?;
        if persist && let Some(app) = app {
            persist_settings(app, None, None, Some(ack.volume))?;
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
        if !volume.is_finite() {
            return Err(PlayerError::Invalid("Enter a finite volume level.").into());
        }
        let clamped = volume.clamp(0.0, 1.0);
        self.shared
            .volume_bits
            .store(clamped.to_bits(), Ordering::Release);
        // One lock binds callback and policy, and serializes it against session install/retirement.
        // Never hold the snapshot lock while calling a backend volume control.
        let (session_id, effective_gain) = {
            let live = self
                .shared
                .live_volume
                .lock()
                .expect("player live volume mutex poisoned");
            let effective = if live.as_ref().is_some_and(|s| s.unity_gain) {
                1.0
            } else {
                clamped
            };
            if let Some(apply) = live.as_ref().and_then(|s| s.control.as_ref()) {
                apply(effective);
            }
            (live.as_ref().and_then(|s| s.session_id), effective)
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
        Ok(ack)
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
        if let Some(app) = app {
            persist_settings(
                app,
                Some(normalized.clone().unwrap_or_default()),
                Some(bit_perfect),
                None,
            )?;
        }
        self.dispatch(|reply| Cmd::SetOutput {
            device: normalized,
            bit_perfect,
            reply,
        })
    }
}

fn persist_settings(
    app: &App,
    device: Option<String>,
    bit_perfect: Option<bool>,
    volume: Option<f32>,
) -> Result<()> {
    let mut patch = SettingsPatch::default();
    patch.audio_output_device = device;
    patch.bit_perfect_mode = bit_perfect;
    patch.player_volume = volume;
    let mut state = app.state();
    state.ensure_open()?;
    let next = state.settings.apply(&app.root, patch)?;
    app.storage.save_settings(&next)?;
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
