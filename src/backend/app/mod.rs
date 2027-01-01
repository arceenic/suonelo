mod bookmarks;
mod startup;
mod state;
mod submit;

pub use submit::{Destination, SubmissionReport};

use crate::{
    data_folder::{DataFolderDto, StorageReadiness},
    media::Media,
    platform::fs_kind::SessionLock,
    qobuz::{Credentials, QobuzClient},
    queue::{self, Queue, QueueSnapshot},
    storage::{Bookmark, BookmarkDto, JournalPolicy, Settings, SettingsDto, Storage},
    vault::{AccountDto, Vault},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{AppHandle, Emitter, ipc::Channel};
use tokio::sync::{Semaphore, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) struct MountedStorage {
    pub storage: Storage,
    pub settings: Settings,
    pub repaired_settings_fields: Vec<String>,
    pub bookmarks: BTreeMap<u64, Bookmark>,
    pub next_bookmark: u64,
    pub has_pending_stages: bool,
    pub lock: SessionLock,
    pub readiness: StorageReadiness,
    pub db_path: PathBuf,
    pub policy: JournalPolicy,
}

pub(super) fn mount_debug_log(
    debug_log: &crate::debug_log::DebugLog,
    readiness: &StorageReadiness,
    config: crate::debug_log::DebugLogConfig,
    repaired_fields: &[String],
) {
    let StorageReadiness::Ready { data_dir, .. } = readiness else {
        return;
    };
    debug_log.mount(data_dir.clone(), config);
    if config.enabled && !repaired_fields.is_empty() {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "repairedFields".to_owned(),
            serde_json::json!(repaired_fields),
        );
        debug_log.record(
            crate::debug_log::LogStatus::Warning,
            crate::debug_log::LogCategory::Settings,
            crate::debug_log::DebugLogVerbosity::Minimal,
            "Settings auto-repaired on startup",
            Some(format!("Repaired fields: {}", repaired_fields.join(", "))),
            Some(fields),
        );
    }
}

pub struct App {
    pub root: PathBuf,
    pub local_root: PathBuf,
    pub storage: Storage,
    pub media: Media,
    pub qobuz: QobuzClient,
    pub(crate) debug_log: Arc<crate::debug_log::DebugLog>,
    pub lyrics_preview: crate::lyrics_preview::LyricsPreviewCache,
    pub(crate) explore_artwork: crate::explore::artwork::ArtworkService,
    pub player: Arc<crate::player::Player>,
    pub(crate) lifecycle: Arc<crate::lifecycle::Lifecycle>,
    power: Mutex<Option<crate::platform::power::Registration>>,
    pub tasks: TaskTracker,
    pub stop: CancellationToken,
    pub(crate) meter: Arc<crate::queue::TransferMeter>,
    pub(crate) scheduler_wakes: crate::queue::WakeCounters,
    pub(crate) schedule_wake: Arc<tokio::sync::Notify>,
    #[cfg(target_os = "linux")]
    pub vault_operations: tokio::sync::Mutex<()>,
    pub(crate) data_folder_operations: tokio::sync::Mutex<()>,
    pub(crate) queue_journal_operations: tokio::sync::Mutex<()>,
    initial_storage: watch::Sender<bool>,
    pending_startup_custom: Mutex<Option<PathBuf>>,
    startup_pending_stages: AtomicBool,
    bookmark_workers: Semaphore,
    pub handle: OnceLock<AppHandle>,
    state: Mutex<AppState>,
}

pub struct AppState {
    pub settings: Settings,
    pub queue: Queue,
    pub bookmarks: BTreeMap<u64, Bookmark>,
    pub(crate) next_bookmark: u64,
    bookmarks_revision: u64,
    bookmark_channels: Vec<Channel<BookmarksSnapshot>>,
    bookmark_requests: BTreeSet<(u64, u64)>,
    bookmark_activity: BTreeMap<u64, i64>,
    pub bookmark_refresh: BTreeSet<u64>,
    pub vault: Vault,
    #[cfg(target_os = "linux")]
    pub(crate) vault_write: Option<crate::account::linux::LinuxVaultWrite>,
    pub account: Option<Credentials>,
    pub(crate) account_summary: Option<crate::qobuz::SessionSummary>,
    pub search: crate::search::Session,
    pub explore: crate::explore::ExploreSession,
    pub fingerprint: Option<String>,
    pub(crate) account_attempt: Option<crate::account::AccountAttempt>,
    pub validating: bool,
    pub account_error: Option<crate::error::AppError>,
    pub account_epoch: u64,
    pub account_cancel: CancellationToken,
    pub closing: bool,
    pub(crate) queue_restore_pending: bool,
    pub(crate) queue_journal_scopes: BTreeSet<String>,
    pub readiness: StorageReadiness,
    pub(crate) relocating: bool,
    pub(crate) session_lock: Option<SessionLock>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarksSnapshot {
    revision: u64,
    bookmarks: Vec<BookmarkDto>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapDto {
    pub settings: SettingsDto,
    pub queue: QueueSnapshot,
    pub bookmarks: Vec<BookmarkDto>,
    pub account: AccountDto,
    pub data_folder: DataFolderDto,
}

impl App {
    pub(crate) fn install_power(&self) {
        self.install_power_with(crate::platform::power::register);
    }

    fn install_power_with(
        &self,
        register: impl FnOnce(
            Arc<crate::lifecycle::Lifecycle>,
        )
            -> std::result::Result<crate::platform::power::Registration, String>,
    ) {
        match register(self.lifecycle.clone()) {
            Ok(registration) => {
                *self
                    .power
                    .lock()
                    .expect("power registration mutex poisoned") = Some(registration);
                eprintln!("System sleep/wake notifications registered.");
            }
            Err(error) => {
                self.debug_log.record(
                    crate::debug_log::LogStatus::Error,
                    crate::debug_log::LogCategory::System,
                    crate::debug_log::DebugLogVerbosity::Minimal,
                    "Power notification registration failed",
                    Some(error.clone()),
                    None,
                );
                eprintln!("System sleep/wake notifications unavailable: {error}");
            }
        }
    }

    pub fn bootstrap_dto(&self) -> BootstrapDto {
        let state = self.state();
        BootstrapDto {
            settings: state.settings.dto(&self.root),
            queue: state.queue.snapshot(),
            bookmarks: state.bookmark_dtos(),
            account: state.account_status(),
            data_folder: state.readiness.dto(&self.local_root),
        }
    }

    pub async fn wait_initial_storage(&self) {
        let mut rx = self.initial_storage.subscribe();
        if *rx.borrow() {
            return;
        }
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => {}
            _ = rx.wait_for(|ready| *ready) => {}
        }
    }

    pub(crate) fn mark_initial_storage_ready(&self) {
        let _ = self.initial_storage.send_replace(true);
    }

    pub(crate) fn apply_mounted_storage(&self, mounted: MountedStorage, notify_bookmarks: bool) {
        self.storage.mount(mounted.storage);
        self.media
            .retarget_storage(mounted.db_path, self.root.clone(), mounted.policy);
        self.startup_pending_stages
            .store(mounted.has_pending_stages, Ordering::Release);
        let readiness = mounted.readiness.clone();
        let repaired_fields = mounted.repaired_settings_fields;
        let debug_config = crate::debug_log::DebugLogConfig {
            enabled: mounted.settings.debug_logging_enabled,
            verbosity: mounted.settings.debug_logging_verbosity,
        };
        let old_lock = {
            let mut state = self.state();
            state
                .queue
                .settings_saved(&mounted.settings, false, self.qobuz.recovery());
            state.settings = mounted.settings;
            state.bookmarks = mounted.bookmarks;
            state.next_bookmark = mounted.next_bookmark;
            state.readiness = mounted.readiness;
            if notify_bookmarks {
                state.bookmarks_changed();
            }
            state.session_lock.replace(mounted.lock)
        };
        drop(old_lock);
        mount_debug_log(&self.debug_log, &readiness, debug_config, &repaired_fields);
        self.player.sync_mounted_settings(self);
    }

    pub(crate) fn apply_relocated_storage(
        &self,
        storage: Storage,
        dest_db: PathBuf,
        policy: JournalPolicy,
        lock: SessionLock,
        readiness: StorageReadiness,
    ) {
        self.storage.mount(storage);
        self.media
            .retarget_storage(dest_db, self.root.clone(), policy);
        let readiness_for_log = readiness.clone();
        let (old_lock, debug_config) = {
            let mut state = self.state();
            state.readiness = readiness;
            let cfg = crate::debug_log::DebugLogConfig {
                enabled: state.settings.debug_logging_enabled,
                verbosity: state.settings.debug_logging_verbosity,
            };
            (state.session_lock.replace(lock), cfg)
        };
        drop(old_lock);
        mount_debug_log(&self.debug_log, &readiness_for_log, debug_config, &[]);
    }

    pub fn state(&self) -> MutexGuard<'_, AppState> {
        self.state.lock().expect("application state mutex poisoned")
    }

    pub fn wake_scheduler(&self) {
        self.schedule_wake.notify_one();
    }

    fn runtime_handle() -> tokio::runtime::Handle {
        tokio::runtime::Handle::try_current()
            .unwrap_or_else(|_| tauri::async_runtime::handle().inner().clone())
    }

    /// Spawns a tracked async task safely even when invoked from a non-Tokio OS or UI thread.
    pub(crate) fn spawn_task<F>(&self, task: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let handle = Self::runtime_handle();
        self.tasks.spawn_on(task, &handle)
    }

    /// Spawns a tracked blocking task safely even when invoked from a non-Tokio OS or UI thread.
    pub(crate) fn spawn_blocking_task<F, T>(&self, task: F) -> tokio::task::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let handle = Self::runtime_handle();
        self.tasks.spawn_blocking_on(task, &handle)
    }

    pub(crate) async fn cleanup_startup_stages(&self) {
        if self.startup_pending_stages.swap(false, Ordering::AcqRel) {
            let _ = self.media.cleanup_stages().await;
        }
    }

    async fn cleanup_shutdown_stages(&self) {
        let needs_cleanup = if self.media.has_retained()
            || self.startup_pending_stages.swap(false, Ordering::AcqRel)
        {
            true
        } else {
            let storage = self.storage.clone();
            tokio::task::spawn_blocking(move || storage.has_pending_media_stages())
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .unwrap_or(true)
        };
        if needs_cleanup {
            let _ = self.media.cleanup_stages().await;
        }
    }

    pub async fn start(self: Arc<Self>) {
        self.lifecycle.start(self.clone());
        let pending_custom = self
            .pending_startup_custom
            .lock()
            .expect("pending startup custom mutex poisoned")
            .take();
        if let Some(custom_dir) = pending_custom {
            crate::data_folder::open_startup_custom(&self, custom_dir).await;
            if self.stop.is_cancelled() {
                return;
            }
        }
        #[cfg(target_os = "macos")]
        if !self.restore_keychain(Vault::read_keychain).await {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            let _ = self.restore_linux_vault(false).await;
            if self.stop.is_cancelled() {
                return;
            }
        }
        let app = self.clone();
        let ready = {
            let state = self.state();
            if state.vault.credentials().is_some() && !state.closing {
                self.tasks.spawn(async move {
                    let _ = crate::account::validate_saved_account(app).await;
                });
            }
            matches!(state.readiness, StorageReadiness::Ready { .. })
        };
        if ready {
            self.cleanup_startup_stages().await;
        }
        queue::scheduler(self).await;
    }

    #[cfg(target_os = "linux")]
    pub async fn restore_linux_vault(&self, retry: bool) -> crate::error::Result<()> {
        let _operation = self.vault_operations.lock().await;
        let profile = {
            let mut state = self.state();
            state.ensure_open()?;
            if retry && state.vault.retry_linux_read() {
                state.account_error = None;
                self.emit_account(state.account_status());
            }
            state.vault.pending_linux_profile()
        };
        if let Some(profile) = profile {
            let loaded = Vault::read_linux(profile, &self.stop).await;
            let mut state = self.state();
            state.ensure_open()?;
            state.vault = loaded;
            self.emit_account(state.account_status());
        }
        self.state().vault.ensure_loaded()
    }

    #[cfg(target_os = "macos")]
    async fn restore_keychain(&self, read: impl FnOnce(String) -> Vault + Send + 'static) -> bool {
        let account = self.state().vault.pending_keychain_account();
        let Some(account) = account else {
            return true;
        };
        // A rebuilt app may wait for a SecurityAgent prompt. Keep the main
        // thread and state mutex free and let quit discard a pending read.
        let loaded = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return false,
            loaded = async { tokio::task::spawn_blocking(move || read(account)).await } => loaded,
        };
        let mut state = self.state();
        if state.closing {
            return false;
        }
        state.vault.finish_keychain_load(loaded);
        self.emit_account(state.account_status());
        true
    }

    pub fn emit_account(&self, status: AccountDto) {
        if let Some(handle) = self.handle.get() {
            let _ = handle.emit("account-changed", status);
        }
    }

    pub fn reject_runtime_account(&self, epoch: u64) {
        let mut state = self.state();
        if let Some(status) = state.reject_runtime_account(epoch) {
            self.emit_account(status);
        }
    }

    pub async fn shutdown(&self) {
        let fingerprint = self.state().fingerprint.clone();
        let registration = self
            .power
            .lock()
            .expect("power registration mutex poisoned")
            .take();
        drop(registration);
        let ready = {
            let mut state = self.state();
            state.closing = true;
            state.queue.shutdown();
            state.clear_account();
            state.vault.clear_memory();
            self.stop.cancel();
            self.tasks.close();
            matches!(state.readiness, StorageReadiness::Ready { .. })
        };
        self.mark_initial_storage_ready();
        self.wake_scheduler();
        self.lyrics_preview.clear();
        self.player.shutdown().await;
        #[cfg(target_os = "linux")]
        drop(self.vault_operations.lock().await);
        self.tasks.wait().await;
        self.clear_queue_checkpoint(fingerprint).await;
        if ready {
            self.cleanup_shutdown_stages().await;
        }
        self.debug_log.flush_and_shutdown().await;
        let session_lock = self.state().session_lock.take();
        drop(session_lock);
    }
}

#[cfg(test)]
mod submission_tests;
