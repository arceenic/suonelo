mod artwork;
mod blocks;
mod control;
mod controls;
mod decoder;
mod decoder_owner;
pub mod dto;
mod flac_seek;
mod ledger;
mod library;
mod output;
mod transport;
#[cfg(all(test, feature = "artwork-qualification"))]
pub(crate) mod artwork_qualification;

use crate::error::{AppError, Result};
use dto::{AudioDeviceDto, LocalTrackEntry, PlayerEvent, PlayerSnapshot};
use output::{OpenedOutput, OutputRequest, VolumeControl, open_output};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use tauri::ipc::Channel;

pub type SinkOpener =
    Arc<dyn Fn(&OutputRequest) -> std::result::Result<OpenedOutput, String> + Send + Sync>;

type DecoderOpener = Arc<
    dyn Fn(&std::path::Path) -> std::result::Result<decoder::PlayerDecoder, String> + Send + Sync,
>;

pub(super) enum Cmd {
    Load {
        queue: Vec<LocalTrackEntry>,
        index: usize,
        device: Option<String>,
        bit_perfect: bool,
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    TogglePause {
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    Seek {
        position_ms: u64,
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    Step {
        delta: isize,
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    Stop {
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    SetOutput {
        device: Option<String>,
        bit_perfect: bool,
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    Suspend {
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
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
    pub decoder_opener: DecoderOpener,
    pub snapshot: Mutex<PlayerSnapshot>,
    pub channels: Mutex<Vec<Channel<PlayerEvent>>>,
    pub live_volume: Mutex<Option<ActiveGain>>,
    pub volume_bits: Arc<AtomicU32>,
    pub position_ms: AtomicU64,
    pub control: Arc<control::ControlSignal>,
    pub cmds: Mutex<VecDeque<QueuedCommand>>,
    pub command_sequence: Arc<AtomicU64>,
    pub generation_sequence: AtomicU64,
    pub queue_revision: AtomicU64,
    pub producer_waits: Arc<AtomicU64>,
    pub closed: AtomicBool,
    pub suspended: AtomicBool,
    pub desired_playing: AtomicBool,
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
        Self::with_decoder_opener(opener, Arc::new(decoder::PlayerDecoder::open))
    }
    fn with_decoder_opener(opener: SinkOpener, decoder_opener: DecoderOpener) -> Self {
        Self {
            shared: Arc::new(Shared {
                opener,
                decoder_opener,
                snapshot: Mutex::new(PlayerSnapshot::default()),
                channels: Mutex::new(Vec::new()),
                live_volume: Mutex::new(None),
                volume_bits: Arc::new(AtomicU32::new(0.7_f32.to_bits())),
                position_ms: AtomicU64::new(0),
                control: Arc::new(control::ControlSignal::new()),
                cmds: Mutex::new(VecDeque::new()),
                command_sequence: Arc::new(AtomicU64::new(0)),
                generation_sequence: AtomicU64::new(0),
                queue_revision: AtomicU64::new(0),
                producer_waits: Arc::new(AtomicU64::new(0)),
                closed: AtomicBool::new(false),
                suspended: AtomicBool::new(false),
                desired_playing: AtomicBool::new(false),
                wake: Condvar::new(),
                worker: Mutex::new(None),
            }),
        }
    }

    pub fn list_devices() -> Result<Vec<AudioDeviceDto>> {
        output::list_audio_devices()
            .map_err(|m| AppError::new("player_devices_failed", "player", m, true))
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn shutdown(&self) {
        let shared = self.shared.clone();
        let _ = tokio::task::spawn_blocking(move || shutdown_sync(&shared)).await;
    }

    fn dispatch(
        &self,
        build: impl FnOnce(mpsc::SyncSender<PlayerSnapshot>) -> Cmd,
    ) -> Result<PlayerSnapshot> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(AppError::new(
                "player_unavailable",
                "player",
                "Audio transport shut down.",
                false,
            ));
        }
        ensure_worker(&self.shared);
        let (tx, rx) = mpsc::sync_channel(1);

        let command_id = {
            let mut q = self.shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
            if self.shared.closed.load(Ordering::Acquire) {
                return Err(AppError::new(
                    "player_unavailable",
                    "player",
                    "Audio transport shut down.",
                    false,
                ));
            }
            let command = build(tx);
            if self.shared.suspended.load(Ordering::Acquire)
                && !matches!(command, Cmd::Suspend { .. } | Cmd::Stop { .. })
            {
                return Err(AppError::new(
                    "application_suspended",
                    "player",
                    "Playback is paused while the computer sleeps.",
                    true,
                ));
            }
            let id = self.shared.command_sequence.fetch_add(1, Ordering::Relaxed) + 1;
            q.push_back(QueuedCommand { id, command });
            self.shared.control.interrupt();
            id
        };
        self.shared.wake.notify_all();
        let snapshot = rx.recv().map_err(|_| {
            AppError::new(
                "player_unavailable",
                "player",
                "Audio worker shut down.",
                false,
            )
        })?;
        if self.shared.command_sequence.load(Ordering::Acquire) != command_id {
            return Err(AppError::new(
                "player_superseded",
                "player",
                "A newer playback command superseded this operation.",
                false,
            ));
        }
        Ok(snapshot)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        shutdown_sync(&self.shared);
    }
}

fn shutdown_sync(shared: &Arc<Shared>) {
    {
        let mut q = shared.cmds.lock().unwrap_or_else(|e| e.into_inner());
        if shared.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let id = shared.command_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        q.push_back(QueuedCommand {
            id,
            command: Cmd::Shutdown,
        });
        shared.control.interrupt();
    }
    shared.wake.notify_all();
    let handle = shared
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn ensure_worker(shared: &Arc<Shared>) {
    let mut guard = shared.worker.lock().unwrap_or_else(|e| e.into_inner());
    if shared.closed.load(Ordering::Acquire) {
        return;
    }
    if guard.as_ref().is_some_and(|h| !h.is_finished()) {
        return;
    }
    let s = shared.clone();
    if let Ok(h) = thread::Builder::new()
        .name("suonelo-audio".into())
        .spawn(move || transport::worker_loop(s))
    {
        *guard = Some(h);
    }
}

pub(super) fn emit_event(shared: &Shared, ev: PlayerEvent) {
    let channels = shared
        .channels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut failed = Vec::new();
    for ch in &channels {
        if ch.send(ev.clone()).is_err() {
            failed.push(ch.id());
        }
    }
    if !failed.is_empty() {
        shared
            .channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|ch| !failed.contains(&ch.id()));
    }
}

#[cfg(test)]
mod engine_tests;

#[cfg(test)]
mod tests;
