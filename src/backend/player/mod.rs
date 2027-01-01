mod artwork;
#[cfg(all(test, feature = "artwork-qualification"))]
pub(crate) mod artwork_qualification;
mod blocks;
mod control;
pub(crate) mod controls;
mod decoder;
mod decoder_owner;
pub mod dto;
mod error;
mod flac_seek;
mod ledger;
mod library;
mod output;
mod transport;

use crate::error::Result;
use dto::{AudioDeviceDto, AudioTransportKind, LocalTrackEntry, PlayerEvent, PlayerSnapshot};
use error::PlayerError;
#[cfg(test)]
use output::backend::OpenerOnlyBackend;
use output::backend::{NativeOutputBackend, OutputBackend};
use output::{OpenedOutput, OutputRequest, VolumeControl};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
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
        device_name: Option<String>,
        device_transport: Option<AudioTransportKind>,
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
        device_name: Option<String>,
        device_transport: Option<AudioTransportKind>,
        bit_perfect: bool,
        reply: mpsc::SyncSender<PlayerSnapshot>,
    },
    DevicesChanged,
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
    hardware_volume_control: bool,
    control: Option<VolumeControl>,
}

type PinClearedHandler = Arc<dyn Fn(&str) + Send + Sync>;
type PinMetadataHandler = Arc<dyn Fn(&str, &str, AudioTransportKind) + Send + Sync>;

pub(super) struct Shared {
    pub backend: Arc<dyn OutputBackend>,
    pub debug_log: Arc<crate::debug_log::DebugLog>,
    pub on_pin_cleared: Mutex<Option<PinClearedHandler>>,
    pub on_pin_metadata_synced: Mutex<Option<PinMetadataHandler>>,
    pub opener: SinkOpener,
    pub decoder_opener: DecoderOpener,
    pub pinned_disconnect_grace: Duration,
    pub recovery_cooldown: Duration,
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
    pub watcher: Mutex<Option<Box<dyn Send>>>,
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
        Self::with_backend(Arc::new(NativeOutputBackend))
    }

    pub(crate) fn new_with_debug_log(debug_log: Arc<crate::debug_log::DebugLog>) -> Self {
        Self::with_backend_and_decoder(
            Arc::new(NativeOutputBackend),
            Arc::new(decoder::PlayerDecoder::open),
            Duration::from_secs(3),
            Duration::from_secs(5),
            debug_log,
        )
    }

    #[cfg(test)]
    pub fn with_opener(opener: SinkOpener) -> Self {
        Self::with_backend(Arc::new(OpenerOnlyBackend(opener)))
    }

    pub(crate) fn with_backend(backend: Arc<dyn OutputBackend>) -> Self {
        Self::with_backend_timing(backend, Duration::from_secs(3), Duration::from_secs(5))
    }

    pub(crate) fn with_backend_timing(
        backend: Arc<dyn OutputBackend>,
        pinned_disconnect_grace: Duration,
        recovery_cooldown: Duration,
    ) -> Self {
        Self::with_backend_and_decoder(
            backend,
            Arc::new(decoder::PlayerDecoder::open),
            pinned_disconnect_grace,
            recovery_cooldown,
            crate::debug_log::DebugLog::inert(),
        )
    }

    #[cfg(test)]
    fn with_decoder_opener(opener: SinkOpener, decoder_opener: DecoderOpener) -> Self {
        Self::with_backend_and_decoder(
            Arc::new(OpenerOnlyBackend(opener)),
            decoder_opener,
            Duration::from_secs(3),
            Duration::from_secs(5),
            crate::debug_log::DebugLog::inert(),
        )
    }

    fn with_backend_and_decoder(
        backend: Arc<dyn OutputBackend>,
        decoder_opener: DecoderOpener,
        pinned_disconnect_grace: Duration,
        recovery_cooldown: Duration,
        debug_log: Arc<crate::debug_log::DebugLog>,
    ) -> Self {
        let opener: SinkOpener = {
            let backend = backend.clone();
            Arc::new(move |req| backend.open_output(req))
        };
        Self {
            shared: Arc::new(Shared {
                backend,
                debug_log,
                on_pin_cleared: Mutex::new(None),
                on_pin_metadata_synced: Mutex::new(None),
                opener,
                decoder_opener,
                pinned_disconnect_grace,
                recovery_cooldown,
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
                watcher: Mutex::new(None),
            }),
        }
    }

    pub(crate) fn set_pin_cleared_handler(&self, handler: PinClearedHandler) {
        *self
            .shared
            .on_pin_cleared
            .lock()
            .expect("player pin-cleared handler mutex poisoned") = Some(handler);
    }

    pub(crate) fn set_pin_metadata_handler(&self, handler: PinMetadataHandler) {
        *self
            .shared
            .on_pin_metadata_synced
            .lock()
            .expect("player pin-metadata handler mutex poisoned") = Some(handler);
    }

    pub fn devices(&self) -> Result<Vec<AudioDeviceDto>> {
        self.shared
            .backend
            .list_devices()
            .map_err(|m| PlayerError::DevicesFailed(m).into_app_error())
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        self.shared
            .snapshot
            .lock()
            .expect("player snapshot mutex poisoned")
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
            return Err(PlayerError::Unavailable("Audio transport shut down.").into());
        }
        ensure_worker(&self.shared);
        ensure_watcher(&self.shared);
        let (tx, rx) = mpsc::sync_channel(1);

        let command_id = {
            let mut q = self.shared.cmds.lock().expect("player cmds mutex poisoned");
            if self.shared.closed.load(Ordering::Acquire) {
                return Err(PlayerError::Unavailable("Audio transport shut down.").into());
            }
            let command = build(tx);
            if self.shared.suspended.load(Ordering::Acquire)
                && !matches!(command, Cmd::Suspend { .. } | Cmd::Stop { .. })
            {
                return Err(PlayerError::Suspended.into());
            }
            let id = self.shared.command_sequence.fetch_add(1, Ordering::Relaxed) + 1;
            q.push_back(QueuedCommand { id, command });
            self.shared.control.interrupt();
            id
        };
        self.shared.wake.notify_all();
        let snapshot = rx
            .recv()
            .map_err(|_| PlayerError::Unavailable("Audio worker shut down."))?;
        if self.shared.command_sequence.load(Ordering::Acquire) != command_id {
            return Err(PlayerError::Superseded.into());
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
        let mut q = shared.cmds.lock().expect("player cmds mutex poisoned");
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
    drop(
        shared
            .watcher
            .lock()
            .expect("player watcher mutex poisoned")
            .take(),
    );
    let handle = shared
        .worker
        .lock()
        .expect("player worker mutex poisoned")
        .take();
    if let Some(h) = handle {
        let _ = h.join();
    }
}

pub(super) fn ensure_watcher(shared: &Arc<Shared>) {
    if !shared.backend.reports_device_topology() || shared.closed.load(Ordering::Acquire) {
        return;
    }
    let mut guard = shared
        .watcher
        .lock()
        .expect("player watcher mutex poisoned");
    if shared.closed.load(Ordering::Acquire) || guard.is_some() {
        return;
    }
    let weak = Arc::downgrade(shared);
    let on_change = Arc::new(move |_kind| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        if shared.closed.load(Ordering::Acquire) || shared.suspended.load(Ordering::Acquire) {
            return;
        }
        enqueue_devices_changed(&shared);
    });
    match shared.backend.watch_devices(on_change) {
        Ok(watcher) => *guard = Some(watcher),
        Err(err) => shared.debug_log.record(
            crate::debug_log::LogStatus::Warning,
            crate::debug_log::LogCategory::Playback,
            crate::debug_log::DebugLogVerbosity::Minimal,
            "Audio device watcher failed to start",
            Some(err),
            None,
        ),
    }
}

pub(super) fn notify_pin_cleared(shared: &Shared, cleared_id: &str) {
    let handler = shared
        .on_pin_cleared
        .lock()
        .expect("player pin-cleared handler mutex poisoned")
        .clone();
    if let Some(cb) = handler {
        cb(cleared_id);
    }
}

pub(super) fn notify_pin_metadata_synced(
    shared: &Shared,
    device_id: &str,
    device_name: &str,
    device_transport: AudioTransportKind,
) {
    let handler = shared
        .on_pin_metadata_synced
        .lock()
        .expect("player pin-metadata handler mutex poisoned")
        .clone();
    if let Some(cb) = handler {
        cb(device_id, device_name, device_transport);
    }
}

pub(super) fn enqueue_devices_changed(shared: &Arc<Shared>) {
    if shared.closed.load(Ordering::Acquire) {
        return;
    }
    ensure_worker(shared);
    {
        let mut q = shared.cmds.lock().expect("player cmds mutex poisoned");
        if shared.closed.load(Ordering::Acquire)
            || q.iter()
                .any(|item| matches!(item.command, Cmd::DevicesChanged))
        {
            return;
        }
        // Keep `command_sequence` untouched and do not interrupt active control signals so
        // background hotplug events never falsely supersede in-flight user commands.
        let id = shared.command_sequence.load(Ordering::Acquire);
        q.push_back(QueuedCommand {
            id,
            command: Cmd::DevicesChanged,
        });
    }
    shared.wake.notify_all();
}

fn ensure_worker(shared: &Arc<Shared>) {
    let mut guard = shared.worker.lock().expect("player worker mutex poisoned");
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
        .expect("player channels mutex poisoned")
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
            .expect("player channels mutex poisoned")
            .retain(|ch| !failed.contains(&ch.id()));
    }
}

#[cfg(test)]
mod engine_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod virtual_audio;

#[cfg(test)]
mod virtual_audio_tests;
