use super::artwork::read_embedded_artwork;
use super::decoder::probe_audio_summary;
use super::dto::{
    AudioTransportKind, LocalTrackEntry, PlayerEvent, PlayerPlaybackState, PlayerSnapshot,
};
use super::error::PlayerError;
use super::{Cmd, Player};
use crate::app::App;
use crate::error::Result;
use crate::platform::paths::is_reparse_or_symlink;
use crate::queue::{FileKind, JobDto, Status};
use std::sync::atomic::Ordering;
use tauri::ipc::Channel;

#[derive(Default)]
pub(super) struct PinnedOutput {
    pub device: Option<String>,
    pub device_name: Option<String>,
    pub device_transport: Option<AudioTransportKind>,
    pub bit_perfect: bool,
}

impl Player {
    fn hydrate_idle_settings(&self, app: &App) -> (PlayerSnapshot, bool) {
        let (mut device, mut device_name, mut device_transport, bit_perfect, volume) = {
            let s = app.state();
            (
                s.settings.audio_output_device.clone(),
                s.settings.audio_output_device_name.clone(),
                s.settings.audio_output_device_transport,
                s.settings.bit_perfect_mode,
                s.settings.player_volume.clamp(0.0, 1.0),
            )
        };
        let mut pinned_absent = false;
        if let Some(pinned_id) = device.clone()
            && self.shared.backend.reports_device_topology()
            && let Ok(devices) = self.shared.backend.list_devices()
        {
            if let Some(found) = devices.iter().find(|d| d.id == pinned_id) {
                let resolved_name = Some(found.name.clone());
                let resolved_transport = Some(found.transport_kind);
                if device_name != resolved_name || device_transport != resolved_transport {
                    let _ = super::controls::sync_persisted_pinned_metadata(
                        app,
                        &found.id,
                        &found.name,
                        found.transport_kind,
                    );
                }
                device_name = resolved_name;
                device_transport = resolved_transport;
            } else if super::transport::should_reset_pin_on_disconnect(device_transport) {
                let _ = super::controls::clear_persisted_pinned_device(app, &pinned_id);
                device = None;
                device_name = None;
                device_transport = None;
            } else {
                pinned_absent = true;
            }
        }
        let mut g = self
            .shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned");
        let mut changed = false;
        if g.state == PlayerPlaybackState::Idle && g.queue.is_empty() {
            changed = g.device != device
                || g.device_name != device_name
                || g.pinned_device_transport != device_transport
                || g.pinned_device_absent != pinned_absent
                || g.bit_perfect_requested != bit_perfect
                || (g.volume - volume).abs() > f32::EPSILON;
            g.device = device;
            g.device_name = device_name;
            g.pinned_device_transport = device_transport;
            g.pinned_device_absent = pinned_absent;
            g.bit_perfect_requested = bit_perfect;
            g.volume = volume;
            self.shared
                .volume_bits
                .store(g.volume.to_bits(), Ordering::Relaxed);
        }
        (g.publish(), changed)
    }

    pub(crate) fn sync_mounted_settings(&self, app: &App) {
        let (snap, changed) = self.hydrate_idle_settings(app);
        if changed {
            super::emit_event(&self.shared, PlayerEvent::Snapshot(Box::new(snap)));
        }
    }

    pub fn subscribe(&self, app: &App, channel: Channel<PlayerEvent>) -> Result<PlayerSnapshot> {
        let (snap, _) = self.hydrate_idle_settings(app);
        let _ = channel.send(PlayerEvent::Snapshot(Box::new(snap.clone())));
        self.shared
            .channels
            .lock()
            .expect("player channels mutex poisoned")
            .push(channel);
        super::ensure_watcher(&self.shared);
        Ok(snap)
    }

    pub fn play_release_from(
        &self,
        app: &App,
        job_id: u64,
        file_id: u64,
    ) -> Result<PlayerSnapshot> {
        let (job, device, device_name, device_transport, bit_perfect, volume) = {
            let state = app.state();
            state.ensure_open()?;
            let job = state.queue.job_for_player(job_id);
            (
                job,
                state.settings.audio_output_device.clone(),
                state.settings.audio_output_device_name.clone(),
                state.settings.audio_output_device_transport,
                state.settings.bit_perfect_mode,
                state.settings.player_volume,
            )
        };
        let job = job.ok_or(PlayerError::Invalid("Release not found in queue."))?;
        self.play_release_job(
            &job,
            file_id,
            PinnedOutput {
                device,
                device_name,
                device_transport,
                bit_perfect,
            },
            volume,
        )
    }

    pub(super) fn play_release_job(
        &self,
        job: &JobDto,
        file_id: u64,
        output: PinnedOutput,
        volume: f32,
    ) -> Result<PlayerSnapshot> {
        let (tracks, index) = build_release_tracks(job, file_id)?;
        let vol = volume.clamp(0.0, 1.0);
        self.shared
            .volume_bits
            .store(vol.to_bits(), Ordering::Relaxed);
        self.shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
            .volume = vol;
        self.dispatch(|reply| Cmd::Load {
            queue: tracks,
            index,
            device: output.device,
            device_name: output.device_name,
            device_transport: output.device_transport,
            bit_perfect: output.bit_perfect,
            reply,
        })
    }

    pub fn track_artwork(&self, app: &App, job_id: u64, file_id: u64) -> Result<Option<String>> {
        let from_player = {
            let g = self
                .shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            g.queue
                .iter()
                .find(|t| t.job_id == job_id && t.file_id == file_id)
                .map(|t| std::path::PathBuf::from(&t.path))
        };
        let path = match from_player {
            Some(path) => path,
            None => {
                let state = app.state();
                state.ensure_open()?;
                state
                    .queue
                    .job_for_player(job_id)
                    .and_then(|j| {
                        j.files.into_iter().find(|f| {
                            f.id == file_id
                                && f.kind == FileKind::Audio
                                && f.status == Status::Completed
                        })
                    })
                    .and_then(|f| f.path)
                    .ok_or(PlayerError::Invalid("Track audio file is unavailable."))?
            }
        };
        read_embedded_artwork(&path).map_err(|m| PlayerError::ArtworkFailed(m).into_app_error())
    }
}

fn build_release_tracks(job: &JobDto, file_id: u64) -> Result<(Vec<LocalTrackEntry>, usize)> {
    let artist = job
        .subtitle
        .split(" \u{00b7} ")
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let mut tracks = Vec::new();
    let mut start_idx = None;
    for f in &job.files {
        if f.kind != FileKind::Audio || f.status != Status::Completed {
            continue;
        }
        let Some(path) = f.path.as_ref() else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            continue;
        }
        let is_preview = f.quality.as_deref() == Some("MP3 preview")
            || path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(" - Preview.mp3"));
        let (mut bit_depth, mut sample_rate) = parse_quality_meta(f.quality.as_deref());
        let mut duration_secs = 0_u32;
        if let Some((secs, b, sr)) = probe_audio_summary(path) {
            duration_secs = secs;
            bit_depth = bit_depth.or(b);
            sample_rate = sr.or(sample_rate);
        }
        if f.id == file_id {
            start_idx = Some(tracks.len());
        }
        tracks.push(LocalTrackEntry {
            job_id: job.id,
            file_id: f.id,
            path: path.to_string_lossy().into_owned(),
            title: f.title.clone(),
            artist: artist.clone(),
            album: f.album.clone().unwrap_or_else(|| job.title.clone()),
            thumbnail: job.thumbnail.as_deref().map(str::to_string),
            duration_secs,
            bit_depth,
            sample_rate,
            is_preview,
        });
    }
    let idx = start_idx.ok_or(PlayerError::Invalid(
        "Selected track is not completed on disk.",
    ))?;
    Ok((tracks, idx))
}

fn parse_quality_meta(quality: Option<&str>) -> (Option<u32>, Option<f64>) {
    let Some(q) = quality else {
        return (None, None);
    };
    let bits = q
        .split("-bit")
        .next()
        .and_then(|s| s.split_whitespace().last())
        .and_then(|n| n.parse::<u32>().ok());
    let rate = q
        .split(" kHz")
        .next()
        .and_then(|s| s.split_whitespace().last())
        .and_then(|n| n.parse::<f64>().ok())
        .map(|khz| khz * 1_000.0);
    (bits, rate)
}

#[cfg(test)]
mod test_api {
    use super::{Cmd, Player};
    use crate::error::Result;
    use crate::player::dto::{LocalTrackEntry, PlayerSnapshot};
    use crate::player::error::PlayerError;
    use std::sync::{Arc, Mutex};
    use tauri::ipc::{Channel, InvokeResponseBody};

    impl Player {
        pub(in crate::player) fn subscribe_raw_events(&self) -> Arc<Mutex<Vec<serde_json::Value>>> {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let ch = Channel::new(move |body: InvokeResponseBody| {
                if let InvokeResponseBody::Json(raw) = body
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                {
                    sink.lock().expect("test events mutex poisoned").push(val);
                }
                Ok(())
            });
            self.shared
                .channels
                .lock()
                .expect("player channels mutex poisoned")
                .push(ch);
            super::super::ensure_watcher(&self.shared);
            events
        }

        pub fn play_queue(
            &self,
            queue: Vec<LocalTrackEntry>,
            index: usize,
        ) -> Result<PlayerSnapshot> {
            if queue.is_empty() || index >= queue.len() {
                return Err(PlayerError::Invalid("Track index out of range.").into());
            }
            let (device, device_name, device_transport, bit_perfect) = {
                let g = self
                    .shared
                    .snapshot
                    .lock()
                    .expect("player snapshot mutex poisoned");
                (
                    g.device.clone(),
                    g.device_name.clone(),
                    g.pinned_device_transport,
                    g.bit_perfect_requested,
                )
            };
            self.dispatch(|reply| Cmd::Load {
                queue,
                index,
                device,
                device_name,
                device_transport,
                bit_perfect,
                reply,
            })
        }
    }
}
