mod bookmarks;
mod startup;
mod state;
use crate::{
    data_folder::{DataFolderDto, StorageReadiness},
    error::{AppError, Result},
    media::Media,
    platform::fs_kind::SessionLock,
    qobuz::{CanonicalResource, Credentials, QobuzClient, ResourceKey, normalize_link},
    queue::{self, Queue, QueueSnapshot},
    storage::{Bookmark, BookmarkDto, JournalPolicy, Settings, SettingsDto, Storage},
    vault::{AccountDto, Vault},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};
use tauri::{AppHandle, Emitter, ipc::Channel};
use tokio::sync::{Semaphore, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub(crate) struct MountedStorage {
    pub storage: Storage,
    pub settings: Settings,
    pub bookmarks: BTreeMap<u64, Bookmark>,
    pub next_bookmark: u64,
    pub lock: SessionLock,
    pub readiness: StorageReadiness,
    pub db_path: PathBuf,
    pub policy: JournalPolicy,
}

pub struct App {
    pub root: PathBuf,
    pub local_root: PathBuf,
    pub storage: Storage,
    pub media: Media,
    pub qobuz: QobuzClient,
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
    pub account_error: Option<AppError>,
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

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Destination {
    Downloads,
    Bookmarks,
}

#[derive(Serialize)]
pub struct RejectedLink {
    url: String,
    reason: String,
}

#[derive(Default, Serialize)]
pub struct SubmissionReport {
    accepted: Vec<String>,
    duplicates: Vec<String>,
    invalid: Vec<RejectedLink>,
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
                *self.power.lock().unwrap_or_else(|error| error.into_inner()) = Some(registration);
                eprintln!("System sleep/wake notifications registered.");
            }
            Err(error) => eprintln!("System sleep/wake notifications unavailable: {error}"),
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
        let old_lock = {
            let mut state = self.state();
            state.readiness = readiness;
            state.session_lock.replace(lock)
        };
        drop(old_lock);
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

    pub async fn start(self: Arc<Self>) {
        self.lifecycle.start(self.clone());
        let pending_custom = self.pending_startup_custom.lock().unwrap().take();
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
            let _ = self.media.cleanup_stages().await;
        }
        queue::scheduler(self).await;
    }

    #[cfg(target_os = "linux")]
    pub async fn restore_linux_vault(&self, retry: bool) -> Result<()> {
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

    pub fn submit(
        self: &Arc<Self>,
        text: String,
        destination: Destination,
    ) -> Result<SubmissionReport> {
        self.submit_with_options(text, destination, None, false)
    }

    pub fn submit_with_options(
        self: &Arc<Self>,
        text: String,
        destination: Destination,
        quality_override: Option<u8>,
        strict_file: bool,
    ) -> Result<SubmissionReport> {
        if quality_override.is_some_and(|tier| !(1..=4).contains(&tier)) {
            return Err(AppError::invalid(
                "links",
                "Choose a quality tier from 1 through 4.",
            ));
        }
        if text.len() > crate::link_import::MAX_LINK_BYTES {
            return Err(AppError::invalid(
                "links",
                "The pasted link list is too large.",
            ));
        }
        let preflight = if strict_file {
            Some(crate::link_import::validate_import_snapshot(&text)?)
        } else {
            None
        };
        let mut report = SubmissionReport::default();
        let mut state = self.state();
        state.ensure_ready()?;
        let mut effective_settings = state.settings.clone();
        if let Some(quality) = quality_override {
            effective_settings.output.quality = quality;
        }
        let mut seen: HashSet<ResourceKey> = match destination {
            Destination::Downloads => HashSet::new(),
            Destination::Bookmarks => state
                .bookmarks
                .values()
                .map(|bookmark| bookmark.key.clone())
                .collect(),
        };
        let is_duplicate = |key: &ResourceKey, seen: &mut HashSet<ResourceKey>| -> bool {
            if !seen.insert(key.clone()) {
                return true;
            }
            matches!(destination, Destination::Downloads)
                && state
                    .queue
                    .is_duplicate_request(key, None, &effective_settings)
        };
        let links = if let Some(preflight) = preflight {
            preflight
                .links
                .into_iter()
                .filter_map(|link| {
                    if !is_duplicate(&link.key, &mut seen) {
                        report.accepted.push(link.original_url.clone());
                        Some(link)
                    } else {
                        report.duplicates.push(link.original_url);
                        None
                    }
                })
                .collect()
        } else {
            text.split_whitespace()
                .filter_map(|raw| match normalize_link(raw) {
                    Ok(link) if !is_duplicate(&link.key, &mut seen) => {
                        report.accepted.push(raw.to_owned());
                        Some(link)
                    }
                    Ok(_) => {
                        report.duplicates.push(raw.to_owned());
                        None
                    }
                    Err(error) => {
                        report.invalid.push(RejectedLink {
                            url: raw.to_owned(),
                            reason: error.message,
                        });
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        self.accept_links(&mut state, links, destination, quality_override)?;
        Ok(report)
    }

    fn accept_links(
        self: &Arc<Self>,
        state: &mut AppState,
        links: Vec<CanonicalResource>,
        destination: Destination,
        quality_override: Option<u8>,
    ) -> Result<()> {
        let reason = state.waiting_reason();
        match destination {
            Destination::Downloads => {
                let settings = state.settings.clone();
                let requests = links
                    .into_iter()
                    .map(queue::QueueEntryRequest::from_link)
                    .collect();
                state
                    .queue
                    .enqueue_requests(requests, &settings, reason, quality_override);
            }
            Destination::Bookmarks if !links.is_empty() => {
                let bookmarks = links
                    .into_iter()
                    .map(|link| {
                        let id = state.next_bookmark;
                        state.next_bookmark += 1;
                        Bookmark::new(id, link, reason.to_owned())
                    })
                    .collect::<Vec<_>>();
                self.storage.save_bookmarks(&bookmarks)?;
                for bookmark in bookmarks {
                    let id = bookmark.dto.id;
                    state
                        .bookmark_activity
                        .insert(id, crate::search::activity::event_time());
                    state.bookmarks.insert(id, bookmark);
                    self.resolve_bookmark(state, id);
                }
                state.bookmarks_changed();
            }
            _ => (),
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        let fingerprint = self.state().fingerprint.clone();
        let registration = self.power.lock().unwrap().take();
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
            let _ = self.media.cleanup_stages().await;
        }
    }
}

#[cfg(test)]
mod submission_tests;
