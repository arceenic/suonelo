mod artwork;
mod decoder;
pub mod dto;
mod flac_seek;
mod output;
mod worker;

#[cfg(test)]
mod tests;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::platform::paths::is_reparse_or_symlink;
use crate::queue::{FileKind, JobDto, Status};
use crate::storage::SettingsPatch;
use artwork::read_embedded_artwork;
use decoder::probe_audio_summary;
use dto::{AudioDeviceDto, LocalTrackEntry, PlayerCheckpoint, PlayerEvent, PlayerGainAck, PlayerPlaybackState, PlayerSnapshot};
use output::{OpenedOutput, OutputRequest, VolumeControl, open_output};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use tauri::ipc::Channel;

pub type SinkOpener = Arc<dyn Fn(&OutputRequest) -> std::result::Result<OpenedOutput, String> + Send + Sync>;

pub(super) enum Cmd {
    Load { queue: Vec<LocalTrackEntry>, index: usize, device: Option<String>, bit_perfect: bool, reply: mpsc::SyncSender<PlayerSnapshot> },
    TogglePause { reply: mpsc::SyncSender<PlayerSnapshot> },
    Seek { position_ms: u64, reply: mpsc::SyncSender<PlayerSnapshot> },
    Step { delta: isize, reply: mpsc::SyncSender<PlayerSnapshot> },
    Stop { reply: mpsc::SyncSender<PlayerSnapshot> },
    SetOutput { device: Option<String>, bit_perfect: bool, reply: mpsc::SyncSender<PlayerSnapshot> },
    Shutdown,
}

pub(super) struct QueuedCommand {
    id: u64,
    command: Cmd,
}

pub(super) struct ActiveGain {
    session_id: Option<u64>,
    unity_gain: bool,
    control: Option<VolumeControl>,
}

pub(super) struct Shared {
    pub opener: SinkOpener,
    pub snapshot: Mutex<PlayerSnapshot>,
    pub channels: Mutex<Vec<Channel<PlayerEvent>>>,
    pub live_volume: Mutex<Option<ActiveGain>>,
    pub volume_bits: AtomicU32,
    pub position_ms: AtomicU64,
    pub cancel_write: AtomicBool,
    pub cmds: Mutex<VecDeque<QueuedCommand>>,
    pub command_sequence: AtomicU64,
    pub wake: Condvar,
    pub worker: Mutex<Option<JoinHandle<()>>>,
}

pub struct Player {
    shared: Arc<Shared>,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    pub fn new() -> Self {
        Self::with_opener(Arc::new(open_output))
    }

    pub fn with_opener(opener: SinkOpener) -> Self {
        Self {
            shared: Arc::new(Shared {
                opener,
                snapshot: Mutex::new(PlayerSnapshot::default()),
                channels: Mutex::new(Vec::new()),
                live_volume: Mutex::new(None),
                volume_bits: AtomicU32::new(0.7_f32.to_bits()),
                position_ms: AtomicU64::new(0),
                cancel_write: AtomicBool::new(false),
                cmds: Mutex::new(VecDeque::new()),
                command_sequence: AtomicU64::new(0),
                wake: Condvar::new(),
                worker: Mutex::new(None),
            }),
        }
    }

    pub fn list_devices() -> Result<Vec<AudioDeviceDto>> {
        output::list_audio_devices().map_err(|m| AppError::new("player_devices_failed", "player", m, true))
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn subscribe(&self, app: &App, channel: Channel<PlayerEvent>) -> Result<PlayerSnapshot> {
        let settings = {
            let s = app.state();
            (s.settings.audio_output_device.clone(), s.settings.bit_perfect_mode, s.settings.player_volume)
        };
        let snap = {
            let mut g = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if g.state == PlayerPlaybackState::Idle && g.queue.is_empty() {
                g.device = settings.0;
                g.bit_perfect_requested = settings.1;
                g.volume = settings.2.clamp(0.0, 1.0);
                self.shared.volume_bits.store(g.volume.to_bits(), Ordering::Relaxed);
            }
            g.publish()
        };
        let _ = channel.send(PlayerEvent::Snapshot(Box::new(snap.clone())));
        self.shared.channels.lock().unwrap_or_else(|e| e.into_inner()).push(channel);
        Ok(snap)
    }

    pub fn play_release_from(&self, app: &App, job_id: u64, file_id: u64) -> Result<PlayerSnapshot> {
        let (job, device, bit_perfect, volume) = {
            let state = app.state();
            state.ensure_open()?;
            let job = state.queue.snapshot().jobs.into_iter().find(|j| j.id == job_id);
            (job, state.settings.audio_output_device.clone(), state.settings.bit_perfect_mode, state.settings.player_volume)
        };
        let job = job.ok_or_else(|| AppError::invalid("player", "Release not found in queue."))?;
        self.play_release_job(&job, file_id, device, bit_perfect, volume)
    }

    pub(super) fn play_release_job(&self, job: &JobDto, file_id: u64, device: Option<String>, bit_perfect: bool, volume: f32) -> Result<PlayerSnapshot> {
        let (tracks, index) = build_release_tracks(job, file_id)?;
        let vol = volume.clamp(0.0, 1.0);
        self.shared.volume_bits.store(vol.to_bits(), Ordering::Relaxed);
        self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).volume = vol;
        self.dispatch(|reply| Cmd::Load { queue: tracks, index, device, bit_perfect, reply })
    }

    #[cfg(test)]
    pub fn play_queue(&self, queue: Vec<LocalTrackEntry>, index: usize) -> Result<PlayerSnapshot> {
        if queue.is_empty() || index >= queue.len() {
            return Err(AppError::invalid("player", "Track index out of range."));
        }
        let (device, bit_perfect) = {
            let g = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            (g.device.clone(), g.bit_perfect_requested)
        };
        self.dispatch(|reply| Cmd::Load { queue, index, device, bit_perfect, reply })
    }

    pub fn toggle_pause(&self) -> Result<PlayerSnapshot> { self.dispatch(|reply| Cmd::TogglePause { reply }) }
    pub fn seek(&self, position_ms: u64) -> Result<PlayerSnapshot> { self.dispatch(|reply| Cmd::Seek { position_ms, reply }) }
    pub fn next(&self) -> Result<PlayerSnapshot> { self.dispatch(|reply| Cmd::Step { delta: 1, reply }) }
    pub fn stop(&self) -> Result<PlayerSnapshot> { self.dispatch(|reply| Cmd::Stop { reply }) }

    pub fn stop_if_active(&self) {
        let active = self.shared.worker.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if active {
            let _ = self.stop();
        }
    }

    /// Position is a decoder-progress estimate until a sink supplies a presentation clock.
    pub fn checkpoint(&self) -> PlayerCheckpoint {
        let g = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        g.checkpoint()
    }

    pub fn previous(&self) -> Result<PlayerSnapshot> {
        let pos = self.checkpoint().position_ms;
        let idx = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).index;
        if pos >= 3_000 || idx == 0 {
            self.seek(0)
        } else {
            self.dispatch(|reply| Cmd::Step { delta: -1, reply })
        }
    }

    #[cfg(test)]
    pub fn set_volume(&self, app: Option<&App>, volume: f32) -> Result<PlayerSnapshot> {
        self.set_volume_with_persist(app, volume, true)
    }

    pub fn set_volume_with_persist(&self, app: Option<&App>, volume: f32, persist: bool) -> Result<PlayerSnapshot> {
        let ack = self.set_transient_volume(volume)?;
        if persist && let Some(app) = app { persist_settings(app, None, None, Some(ack.volume))?; }
        let snap = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner()).publish();
        if persist { emit_event(&self.shared, PlayerEvent::Snapshot(Box::new(snap.clone()))); }
        Ok(snap)
    }

    pub fn set_transient_volume(&self, volume: f32) -> Result<PlayerGainAck> {
        if !volume.is_finite() {
            return Err(AppError::invalid("player", "Enter a finite volume level."));
        }
        let clamped = volume.clamp(0.0, 1.0);
        self.shared.volume_bits.store(clamped.to_bits(), Ordering::Release);
        // One lock binds callback and policy, and serializes it against session install/retirement.
        // Never hold the snapshot lock while calling a backend volume control.
        let (session_id, effective_gain) = {
            let live = self.shared.live_volume.lock().unwrap_or_else(|e| e.into_inner());
            let effective = if live.as_ref().is_some_and(|s| s.unity_gain) { 1.0 } else { clamped };
            if let Some(apply) = live.as_ref().and_then(|s| s.control.as_ref()) { apply(effective); }
            (live.as_ref().and_then(|s| s.session_id), effective)
        };
        let ack = {
            let mut g = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.volume = clamped;
            PlayerGainAck { generation: g.generation, track: g.track, session_id, volume: clamped, effective_gain }
        };
        Ok(ack)
    }

    pub fn track_artwork(&self, app: &App, job_id: u64, file_id: u64) -> Result<Option<String>> {
        let from_player = {
            let g = self.shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.queue.iter()
                .find(|t| t.job_id == job_id && t.file_id == file_id)
                .map(|t| std::path::PathBuf::from(&t.path))
        };
        let path = match from_player {
            Some(path) => path,
            None => {
                let state = app.state();
                state.ensure_open()?;
                state.queue.snapshot().jobs.into_iter()
                    .find(|j| j.id == job_id)
                    .and_then(|j| j.files.into_iter().find(|f| f.id == file_id && f.kind == FileKind::Audio && f.status == Status::Completed))
                    .and_then(|f| f.path)
                    .ok_or_else(|| AppError::invalid("player", "Track audio file is unavailable."))?
            }
        };
        read_embedded_artwork(&path).map_err(|m| AppError::new("player_artwork_failed", "player", m, false))
    }

    pub fn set_output(&self, app: Option<&App>, device: Option<String>, bit_perfect: bool) -> Result<PlayerSnapshot> {
        let normalized = device.and_then(|d| {
            let t = d.trim();
            (!t.is_empty()).then(|| t.to_owned())
        });
        if let Some(app) = app {
            persist_settings(app, Some(normalized.clone().unwrap_or_default()), Some(bit_perfect), None)?;
        }
        self.dispatch(|reply| Cmd::SetOutput { device: normalized, bit_perfect, reply })
    }

    pub async fn shutdown(&self) {
        let shared = self.shared.clone();
        let _ = tokio::task::spawn_blocking(move || shutdown_sync(&shared)).await;
    }

    fn dispatch(&self, build: impl FnOnce(mpsc::SyncSender<PlayerSnapshot>) -> Cmd) -> Result<PlayerSnapshot> {
        ensure_worker(&self.shared);
        let (tx, rx) = mpsc::sync_channel(1);
        self.shared.cancel_write.store(true, Ordering::Release);
        {
            let mut q = self.shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
            let id = self.shared.command_sequence.fetch_add(1, Ordering::Relaxed) + 1;
            q.push_back(QueuedCommand { id, command: build(tx) });
        }
        self.shared.wake.notify_all();
        rx.recv().map_err(|_| AppError::new("player_unavailable", "player", "Audio worker shut down.", false))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        shutdown_sync(&self.shared);
    }
}

fn shutdown_sync(shared: &Arc<Shared>) {
    shared.cancel_write.store(true, Ordering::Release);
    {
        let mut q = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
        let id = shared.command_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        q.push_back(QueuedCommand { id, command: Cmd::Shutdown });
    }
    shared.wake.notify_all();
    let handle = shared.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn ensure_worker(shared: &Arc<Shared>) {
    let mut guard = shared.worker.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|h| !h.is_finished()) {
        return;
    }
    let s = shared.clone();
    if let Ok(h) = thread::Builder::new().name("suonelo-audio".into()).spawn(move || worker::worker_loop(s)) {
        *guard = Some(h);
    }
}

fn persist_settings(app: &App, device: Option<String>, bit_perfect: Option<bool>, volume: Option<f32>) -> Result<()> {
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

fn build_release_tracks(job: &JobDto, file_id: u64) -> Result<(Vec<LocalTrackEntry>, usize)> {
    let artist = job.subtitle.split(" \u{00b7} ").next().unwrap_or("").trim().to_string();
    let mut tracks = Vec::new();
    let mut start_idx = None;
    for f in &job.files {
        if f.kind != FileKind::Audio || f.status != Status::Completed { continue; }
        let Some(path) = f.path.as_ref() else { continue };
        let Ok(meta) = std::fs::symlink_metadata(path) else { continue };
        if is_reparse_or_symlink(&meta) || !meta.is_file() { continue; }
        let is_preview = f.quality.as_deref() == Some("MP3 preview")
            || path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(" - Preview.mp3"));
        let (mut bit_depth, mut sample_rate) = parse_quality_meta(f.quality.as_deref());
        let mut duration_secs = 0_u32;
        if let Some((secs, b, sr)) = probe_audio_summary(path) {
            duration_secs = secs;
            bit_depth = bit_depth.or(b);
            sample_rate = sr.or(sample_rate);
        }
        if f.id == file_id { start_idx = Some(tracks.len()); }
        tracks.push(LocalTrackEntry {
            job_id: job.id, file_id: f.id, path: path.to_string_lossy().into_owned(),
            title: f.title.clone(), artist: artist.clone(),
            album: f.album.clone().unwrap_or_else(|| job.title.clone()),
            thumbnail: job.thumbnail.as_deref().map(str::to_string),
            duration_secs, bit_depth, sample_rate, is_preview,
        });
    }
    let idx = start_idx.ok_or_else(|| AppError::invalid("player", "Selected track is not completed on disk."))?;
    Ok((tracks, idx))
}

fn parse_quality_meta(quality: Option<&str>) -> (Option<u32>, Option<f64>) {
    let Some(q) = quality else { return (None, None) };
    let bits = q.split("-bit").next().and_then(|s| s.split_whitespace().last()).and_then(|n| n.parse::<u32>().ok());
    let rate = q.split(" kHz").next().and_then(|s| s.split_whitespace().last()).and_then(|n| n.parse::<f64>().ok()).map(|khz| khz * 1_000.0);
    (bits, rate)
}

pub(super) fn emit_event(shared: &Shared, ev: PlayerEvent) {
    let channels = shared.channels.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut failed = Vec::new();
    for ch in &channels {
        if ch.send(ev.clone()).is_err() {
            failed.push(ch.id());
        }
    }
    if !failed.is_empty() {
        shared.channels.lock().unwrap_or_else(|e| e.into_inner()).retain(|ch| !failed.contains(&ch.id()));
    }
}
