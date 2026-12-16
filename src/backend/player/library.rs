use super::artwork::read_embedded_artwork;
use super::decoder::probe_audio_summary;
use super::dto::{LocalTrackEntry, PlayerEvent, PlayerPlaybackState, PlayerSnapshot};
use super::error::PlayerError;
use super::{Cmd, Player};
use crate::app::App;
use crate::error::Result;
use crate::platform::paths::is_reparse_or_symlink;
use crate::queue::{FileKind, JobDto, Status};
use std::sync::atomic::Ordering;
use tauri::ipc::Channel;

impl Player {
    pub fn subscribe(&self, app: &App, channel: Channel<PlayerEvent>) -> Result<PlayerSnapshot> {
        let settings = {
            let s = app.state();
            (
                s.settings.audio_output_device.clone(),
                s.settings.bit_perfect_mode,
                s.settings.player_volume,
            )
        };
        let snap = {
            let mut g = self
                .shared
                .snapshot
                .lock()
                .expect("player snapshot mutex poisoned");
            if g.state == PlayerPlaybackState::Idle && g.queue.is_empty() {
                g.device = settings.0;
                g.bit_perfect_requested = settings.1;
                g.volume = settings.2.clamp(0.0, 1.0);
                self.shared
                    .volume_bits
                    .store(g.volume.to_bits(), Ordering::Relaxed);
            }
            g.publish()
        };
        let _ = channel.send(PlayerEvent::Snapshot(Box::new(snap.clone())));
        self.shared
            .channels
            .lock()
            .expect("player channels mutex poisoned")
            .push(channel);
        Ok(snap)
    }

    pub fn play_release_from(
        &self,
        app: &App,
        job_id: u64,
        file_id: u64,
    ) -> Result<PlayerSnapshot> {
        let (job, device, bit_perfect, volume) = {
            let state = app.state();
            state.ensure_open()?;
            let job = state.queue.job_for_player(job_id);
            (
                job,
                state.settings.audio_output_device.clone(),
                state.settings.bit_perfect_mode,
                state.settings.player_volume,
            )
        };
        let job = job.ok_or(PlayerError::Invalid("Release not found in queue."))?;
        self.play_release_job(&job, file_id, device, bit_perfect, volume)
    }

    pub(super) fn play_release_job(
        &self,
        job: &JobDto,
        file_id: u64,
        device: Option<String>,
        bit_perfect: bool,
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
            device,
            bit_perfect,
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

    impl Player {
        pub fn play_queue(
            &self,
            queue: Vec<LocalTrackEntry>,
            index: usize,
        ) -> Result<PlayerSnapshot> {
            if queue.is_empty() || index >= queue.len() {
                return Err(PlayerError::Invalid("Track index out of range.").into());
            }
            let (device, bit_perfect) = {
                let g = self
                    .shared
                    .snapshot
                    .lock()
                    .expect("player snapshot mutex poisoned");
                (g.device.clone(), g.bit_perfect_requested)
            };
            self.dispatch(|reply| Cmd::Load {
                queue,
                index,
                device,
                bit_perfect,
                reply,
            })
        }
    }
}
