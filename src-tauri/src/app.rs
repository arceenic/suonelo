use crate::{
    data_folder::{DataFolderDto, StorageReadiness, open_storage_blocking, plan_startup, StartupPlan},
    error::{AppError, Result},
    locations::{BootstrapConfig, DataFolderMode},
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
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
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
    pub player: Arc<crate::player::Player>,
    pub tasks: TaskTracker,
    pub stop: CancellationToken,
    pub(crate) meter: Arc<crate::queue::TransferMeter>,
    pub(crate) schedule_wake: Arc<tokio::sync::Notify>,
    #[cfg(target_os = "linux")]
    pub vault_operations: tokio::sync::Mutex<()>,
    pub(crate) data_folder_operations: tokio::sync::Mutex<()>,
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
    #[cfg(not(target_os = "macos"))]
    pub fn initialize() -> Result<Arc<Self>> {
        let local_root = crate::platform::paths::local_app_root()?;
        Self::initialize_from_local_root(local_root, None)
    }

    #[cfg(test)]
    pub(crate) fn initialize_root(root: PathBuf) -> Result<Arc<Self>> {
        let data = root.join("data");
        let mounted = open_storage_blocking(DataFolderMode::AppData, &data)?;
        let vault = Vault::new(data.join("credentials.vault"));
        Self::build_instance(root.clone(), root, Some(mounted), StorageReadiness::NeedsInitialChoice, vault, None)
    }

    #[cfg(target_os = "macos")]
    pub fn initialize_macos(root: PathBuf, qa_name: Option<&str>) -> Result<Arc<Self>> {
        Self::initialize_from_local_root(root, qa_name)
    }

    pub(crate) fn initialize_from_local_root(
        local_root: PathBuf,
        qa_name: Option<&str>,
    ) -> Result<Arc<Self>> {
        match plan_startup(&local_root)? {
            StartupPlan::NeedsChoice => {
                let vault = local_vault(&local_root, None, qa_name);
                Self::build_instance(
                    local_root.clone(),
                    local_root,
                    None,
                    StorageReadiness::NeedsInitialChoice,
                    vault,
                    None,
                )
            }
            StartupPlan::Local {
                mode,
                app_root,
                data_dir,
                adopt_config,
            } => {
                let mounted = open_storage_blocking(mode, &data_dir)?;
                if let Some(config) = adopt_config {
                    BootstrapConfig::save(&local_root, &config)?;
                }
                let legacy_dir =
                    (mode == DataFolderMode::LegacyPortable).then_some(data_dir.as_path());
                let vault = local_vault(&local_root, legacy_dir, qa_name);
                Self::build_instance(
                    app_root,
                    local_root,
                    Some(mounted),
                    StorageReadiness::NeedsInitialChoice,
                    vault,
                    None,
                )
            }
            StartupPlan::Custom { data_dir } => {
                let vault = local_vault(&local_root, None, qa_name);
                let readiness = StorageReadiness::Offline {
                    path: data_dir.clone(),
                    reason: "Connecting to data folder...".into(),
                };
                Self::build_instance(
                    local_root.clone(),
                    local_root,
                    None,
                    readiness,
                    vault,
                    Some(data_dir),
                )
            }
        }
    }

    fn build_instance(
        root: PathBuf,
        local_root: PathBuf,
        mounted: Option<MountedStorage>,
        fallback_readiness: StorageReadiness,
        vault: Vault,
        pending_startup_custom: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("suonelo/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .https_only(true)
            .build()
            .map_err(|_| {
                AppError::new(
                    "http_client",
                    "network",
                    "Could not initialize media networking.",
                    true,
                )
            })?;
        let qobuz = QobuzClient::new().map_err(|error| AppError::qobuz(error, "network"))?;
        let meter = Arc::new(crate::queue::TransferMeter::default());
        let schedule_wake = Arc::new(tokio::sync::Notify::new());
        let initial_ready = pending_startup_custom.is_none();
        let (initial_storage, _) = watch::channel(initial_ready);
        let (storage, media, settings, bookmarks, next_bookmark, lock, readiness) = match mounted {
            Some(m) => {
                let media = Media::new(client, m.db_path, root.clone());
                (
                    m.storage,
                    media,
                    m.settings,
                    m.bookmarks,
                    m.next_bookmark,
                    Some(m.lock),
                    m.readiness,
                )
            }
            None => {
                let media = Media::new(client, local_root.join("data/suonelo.sqlite3"), root.clone());
                (
                    Storage::pending(),
                    media,
                    Settings::default(),
                    BTreeMap::new(),
                    1,
                    None,
                    fallback_readiness,
                )
            }
        };
        Ok(Arc::new(Self {
            root,
            local_root,
            storage,
            media,
            qobuz,
            lyrics_preview: crate::lyrics_preview::LyricsPreviewCache::default(),
            player: Arc::new(crate::player::Player::new()),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
            meter,
            schedule_wake: schedule_wake.clone(),
            #[cfg(target_os = "linux")]
            vault_operations: tokio::sync::Mutex::new(()),
            data_folder_operations: tokio::sync::Mutex::new(()),
            initial_storage,
            pending_startup_custom: Mutex::new(pending_startup_custom),
            bookmark_workers: Semaphore::new(4),
            handle: OnceLock::new(),
            state: Mutex::new(AppState {
                queue: Queue::new_with_wake(&settings, schedule_wake),
                settings,
                bookmarks,
                next_bookmark,
                bookmarks_revision: 0,
                bookmark_channels: Vec::new(),
                bookmark_requests: BTreeSet::new(),
                bookmark_activity: BTreeMap::new(),
                bookmark_refresh: BTreeSet::new(),
                vault,
                #[cfg(target_os = "linux")]
                vault_write: None,
                account: None,
                account_summary: None,
                search: crate::search::Session::default(),
                explore: crate::explore::ExploreSession::default(),
                fingerprint: None,
                account_attempt: None,
                validating: false,
                account_error: None,
                account_epoch: 0,
                account_cancel: CancellationToken::new(),
                closing: false,
                readiness,
                relocating: false,
                session_lock: lock,
            }),
        }))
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

    pub async fn start(self: Arc<Self>) {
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
        if state.account_epoch != epoch || state.closing || state.account.is_none() {
            return;
        }
        state.clear_account();
        state.account_error = Some(AppError::new(
            "invalid_token",
            "account",
            "Qobuz rejected the saved token. Enter a replacement token.",
            false,
        ));
        let reason = state.waiting_reason();
        state.queue.account_changed(reason, true);
        self.emit_account(state.account_status());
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
                    state.bookmark_activity.insert(id, crate::search::activity::event_time());
                    state.bookmarks.insert(id, bookmark);
                    self.resolve_bookmark(&mut state, id);
                }
                state.bookmarks_changed();
            }
            _ => (),
        }
        Ok(report)
    }

    pub fn download_bookmarks(self: &Arc<Self>, ids: Option<Vec<u64>>) -> Result<SubmissionReport> {
        let ids = ids.map(|ids| ids.into_iter().collect::<HashSet<_>>());
        let mut state = self.state();
        state.ensure_ready()?;
        let settings = state.settings.clone();
        let mut seen: HashSet<ResourceKey> = HashSet::new();
        let mut report = SubmissionReport::default();
        let mut refresh = Vec::new();
        let requests = state
            .bookmarks
            .values()
            .filter(|bookmark| {
                ids.as_ref()
                    .is_none_or(|ids| ids.contains(&bookmark.dto.id))
            })
            .filter_map(|bookmark| {
                let release_id = if bookmark.key.kind == crate::qobuz::ResourceKind::Album {
                    Some(bookmark.key.id.clone())
                } else {
                    bookmark.release_id.clone()
                };
                if !seen.insert(bookmark.key.clone())
                    || state.queue.is_duplicate_request(
                        &bookmark.key,
                        release_id.as_deref(),
                        &settings,
                    )
                {
                    report.duplicates.push(bookmark.dto.url.clone());
                    return None;
                }
                if bookmark.fingerprint != state.fingerprint || bookmark.dto.reason.is_some() {
                    refresh.push(bookmark.dto.id);
                }
                report.accepted.push(bookmark.dto.url.clone());
                Some(queue::QueueEntryRequest {
                    link: CanonicalResource {
                        key: bookmark.key.clone(),
                        original_url: bookmark.dto.url.clone(),
                    },
                    release_id,
                    album_title: bookmark.dto.album_name.clone(),
                    album_artist: bookmark.dto.album_artist.clone(),
                    total_tracks: None,
                    search_origin: false,
                })
            })
            .collect();
        let reason = state.waiting_reason();
        state.queue.enqueue_requests(requests, &settings, reason, None);
        for id in refresh {
            self.resolve_bookmark(&mut state, id);
        }
        Ok(report)
    }

    pub fn resolve_bookmark(self: &Arc<Self>, state: &mut AppState, id: u64) {
        let Some(bookmark) = state.bookmarks.get(&id) else {
            return;
        };
        let Some(account) = state
            .account
            .clone()
            .filter(|_| !state.closing)
        else {
            state.bookmark_refresh.insert(id);
            return;
        };
        let Some(fingerprint) = state.fingerprint.clone() else {
            return;
        };
        state.bookmark_refresh.remove(&id);
        let epoch = state.account_epoch;
        if !state.bookmark_requests.insert((id, epoch)) {
            return;
        }
        let key = bookmark.key.clone();
        let activity_at = state.bookmark_activity.get(&id).copied();
        let expand_activity = activity_at.is_some()
            && !matches!(key.kind, crate::qobuz::ResourceKind::Album | crate::qobuz::ResourceKind::Track);
        let app = self.clone();
        let cancel = state.account_cancel.clone();
        self.tasks.spawn(async move {
            let result = tokio::select! {
                _ = cancel.cancelled() => None,
                result = async {
                    let _worker = app.bookmark_workers.acquire().await.ok();
                    let mut summary = app.qobuz.resolve_bookmark_summary(&key, &account).await?;
                    if let Some(url) = &summary.thumbnail_url {
                        summary.thumbnail = app.media.thumbnail(url).await;
                    }
                    let credits = if expand_activity {
                        let resolved = tokio::time::timeout(Duration::from_secs(8), app.qobuz.resolve_resource_for_job(&key, &account, false, false)).await;
                        resolved.ok().and_then(std::result::Result::ok)
                            .map(|plan| plan.tracks.iter().filter_map(|track| {
                                crate::search::activity::Credit::from_track(track, key.kind)
                            }).collect::<HashSet<_>>().into_iter().collect::<Vec<_>>())
                            .unwrap_or_default()
                    } else {
                        summary.activity.iter().cloned().collect::<Vec<_>>()
                    };
                    Ok::<_, crate::qobuz::QobuzError>((summary, credits))
                } => Some(result),
            };
            if result.as_ref().is_some_and(|result| {
                result
                    .as_ref()
                    .is_err_and(|error| error.code == "invalid_token")
            }) {
                app.reject_runtime_account(epoch);
            }
            let writer = app.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let mut state = writer.state();
                state.bookmark_requests.remove(&(id, epoch));
                if state.account_epoch != epoch || state.closing {
                    return;
                }
                let Some(mut next) = state.bookmarks.get(&id).cloned() else {
                    return;
                };
                let Some(result) = result else {
                    return;
                };
                let credits = match result {
                    Ok((summary, credits)) => {
                        next.update(summary, fingerprint);
                        credits
                    }
                    Err(error) => {
                        next.dto.reason = Some(error.message);
                        Vec::new()
                    }
                };
                let saved = if let Some(at) = activity_at {
                    writer.storage.save_bookmarks_with_activity(std::slice::from_ref(&next), &[], &credits, at)
                } else {
                    writer.storage.save_bookmarks([&next])
                };
                if let Err(error) = saved {
                    next.dto.reason = Some(error.message);
                } else if !credits.is_empty() {
                    state.bookmark_activity.remove(&id);
                }
                state.bookmarks.insert(id, next);
                state.bookmarks_changed();
            })
            .await;
        });
    }

    pub async fn shutdown(&self) {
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
        if ready {
            let _ = self.media.cleanup_stages().await;
        }
    }
}

fn local_vault(
    local_root: &Path,
    legacy_data_dir: Option<&Path>,
    qa_name: Option<&str>,
) -> Vault {
    #[cfg(target_os = "macos")]
    {
        let _ = (local_root, legacy_data_dir);
        return Vault::keychain(qa_name);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (legacy_data_dir, qa_name);
        return Vault::linux(local_root);
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = qa_name;
        if let Some(dir) = legacy_data_dir {
            let portable_vault = dir.join("credentials.vault");
            if portable_vault.is_file() {
                return Vault::new(portable_vault);
            }
        }
        Vault::new(local_root.join("data").join("credentials.vault"))
    }
}

impl AppState {
    pub fn ensure_open(&self) -> Result<()> {
        if self.closing {
            Err(AppError::new(
                "closing",
                "application",
                "The application is closing.",
                false,
            ))
        } else {
            Ok(())
        }
    }

    pub fn ensure_ready(&self) -> Result<()> {
        self.ensure_open()?;
        if !matches!(self.readiness, StorageReadiness::Ready { .. }) {
            return Err(AppError::new(
                "storage_not_ready",
                "storage",
                "Choose or reconnect a data folder first.",
                true,
            ));
        }
        Ok(())
    }

    pub fn account_state(&self) -> &'static str {
        let validating = self.validating;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let validating = validating || self.vault.is_loading();
        if validating {
            "validating"
        } else if self.account.is_some() {
            "ready"
        } else if self
            .account_error
            .as_ref()
            .is_some_and(|error| error.code == "invalid_token")
        {
            "rejected"
        } else if self.vault.credentials().is_some() {
            "unvalidated"
        } else {
            "missing"
        }
    }

    pub fn account_status(&self) -> AccountDto {
        let credentials = self.vault.credentials();
        AccountDto {
            state: self.account_state(),
            epoch: self.account_epoch,
            has_token: credentials.is_some(),
            has_saved_credentials: self.vault.has_saved_credentials(),
            has_app_id: credentials.is_some_and(|value| !value.app_id.is_empty()),
            has_secret: credentials.is_some_and(|value| !value.app_secret.is_empty()),
            #[cfg(target_os = "macos")]
            has_remembered_app_pair: self.vault.has_remembered_app_pair(),
            #[cfg(target_os = "macos")]
            can_remember_saved_app_pair: self.vault.can_remember_saved_app_pair(),
            access_mode: self.account.as_ref().map_or(crate::qobuz::AccessMode::Unknown, |value| value.access_mode),
            tier_label: self.account_summary.as_ref().and_then(|summary| summary.tier_label.clone()),
            masked_hint: self.account_summary.as_ref().and_then(|summary| summary.masked_hint.clone()),
            auth_method: self.account_summary.as_ref().and_then(|summary| summary.auth_method),
            reason_code: self.account_error.as_ref().or_else(|| self.vault.load_error()).map(|error| error.code),
            reason: self
                .account_error
                .as_ref()
                .map(|error| error.message.clone())
                .or_else(|| self.vault.replacement_reason()),
        }
    }

    pub fn waiting_reason(&self) -> &'static str {
        match self.account_state() {
            "ready" => "Waiting to start.",
            "validating" => "Validating saved Qobuz credentials.",
            "rejected" => "Qobuz rejected the token. Enter a replacement token.",
            "unvalidated" => "Retry Qobuz account validation to start downloads.",
            _ => "Set up a Qobuz account to start downloads.",
        }
    }

    pub fn clear_account(&mut self) {
        self.search.invalidate();
        self.explore.clear();
        self.bookmark_refresh.extend(self.bookmark_requests.iter()
            .filter(|(_, epoch)| *epoch == self.account_epoch).map(|(id, _)| *id));
        self.account_epoch += 1;
        self.account_cancel.cancel();
        self.account_cancel = CancellationToken::new();
        self.account = None;
        self.account_summary = None;
        if let Some(attempt) = self.account_attempt.take() {
            attempt.cancel.cancel();
        }
        self.fingerprint = None;
        self.validating = false;
        self.account_error = None;
    }

    pub fn bookmark_dtos(&self) -> Vec<BookmarkDto> {
        self.bookmarks
            .values()
            .map(|bookmark| {
                let mut dto = bookmark.dto.clone();
                dto.resource_kind = Some(bookmark.key.kind);
                dto
            })
            .collect()
    }

    pub fn subscribe_bookmarks(&mut self, channel: Channel<BookmarksSnapshot>) {
        let initial = BookmarksSnapshot {
            revision: self.bookmarks_revision,
            bookmarks: self.bookmark_dtos(),
        };
        if channel.send(initial).is_ok() {
            self.bookmark_channels.push(channel);
        }
    }

    pub fn bookmarks_changed(&mut self) {
        self.bookmark_activity.retain(|id, _| self.bookmarks.contains_key(id));
        self.bookmarks_revision += 1;
        if !self.bookmark_channels.is_empty() {
            let snapshot = BookmarksSnapshot {
                revision: self.bookmarks_revision,
                bookmarks: self.bookmark_dtos(),
            };
            self.bookmark_channels
                .retain(|channel| channel.send(snapshot.clone()).is_ok());
        }
    }
}

#[cfg(test)]
mod submission_tests {
    use super::*;
    use fs2::FileExt;
    use std::fs::{self, OpenOptions};

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn lock_path_io_error_is_storage_failure_before_database_open() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        crate::platform::paths::ensure_data_dir(&data, false).unwrap();
        std::fs::create_dir_all(data.join("session.lock")).unwrap();
        let error = App::initialize_root(directory.path().to_owned()).err().unwrap();
        assert_eq!(
            error.code,
            if cfg!(target_os = "linux") {
                "profile_storage"
            } else {
                "portable_storage"
            }
        );
        assert!(!data.join("suonelo.sqlite3").exists());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn pending_keychain_read_leaves_state_and_shutdown_responsive() {
        let directory = tempfile::tempdir().unwrap();
        let app = App::initialize_macos(directory.path().to_owned(), Some("keychain-startup-test"))
            .unwrap();
        let fixture_path = directory.path().join("credentials.vault");
        let (started, worker_started) = tokio::sync::oneshot::channel();
        let (unblock, blocked) = std::sync::mpsc::channel();
        let startup_app = app.clone();
        let startup = tokio::spawn(async move {
            startup_app
                .restore_keychain(move |account| {
                    assert_eq!(account, "qa:keychain-startup-test");
                    started.send(()).unwrap();
                    let _ = blocked.recv_timeout(Duration::from_secs(5));
                    Vault::new(fixture_path)
                })
                .await
        });
        worker_started.await.unwrap();
        {
            let mut state = app.state();
            assert_eq!(state.account_status().state, "validating");
            assert_eq!(state.vault.reset().unwrap_err().code, "vault_loading");
            let save = state.vault.save(Credentials::default(), "123".into(), false);
            assert_eq!(save.unwrap_err().code, "vault_loading");
        }
        tokio::time::timeout(Duration::from_secs(1), app.shutdown())
            .await
            .unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), startup).await;
        let _ = unblock.send(());
        assert!(!result.unwrap().unwrap());
        assert!(app.state().vault.is_loading());
    }

    #[test]
    fn shared_session_lock_blocks_migration_before_any_database_change() {
        let directory = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(directory.path()).unwrap();
        let data = root.join("data");
        crate::platform::paths::ensure_data_dir(&data, false).unwrap();
        let old = data.join("qbdlx.sqlite3");
        fs::write(&old, b"legacy profile must remain untouched").unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(data.join("session.lock"))
            .unwrap();
        FileExt::try_lock_exclusive(&lock).unwrap();
        let error = App::initialize_root(root)
            .err()
            .expect("locked profile must be rejected");
        assert_eq!(error.code, "session_open");
        assert_eq!(
            fs::read(old).unwrap(),
            b"legacy profile must remain untouched"
        );
        assert!(!data.join("suonelo.sqlite3").exists());
        assert!(!data.join("suonelo-migration.json").exists());
    }

    #[tokio::test]
    async fn import_preflight_and_invalid_quality_do_not_mutate_either_destination() {
        let directory = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(directory.path()).unwrap();
        let app = App::initialize_root(root.clone()).unwrap();
        let good = "https://open.qobuz.com/album/import-one";
        let mixed = format!("{good}\nnot-a-url");
        assert!(
            app.submit_with_options(mixed.clone(), Destination::Downloads, Some(2), true)
                .is_err()
        );
        assert!(
            app.submit_with_options(mixed, Destination::Bookmarks, None, true)
                .is_err()
        );
        assert!(app.state().queue.snapshot().jobs.is_empty());
        assert!(app.state().bookmarks.is_empty());
        for tier in [0, 5, 255] {
            assert!(
                app.submit_with_options(good.into(), Destination::Downloads, Some(tier), false)
                    .is_err()
            );
        }
        assert!(app.state().queue.snapshot().jobs.is_empty());

        let path = root.join("import.txt");
        fs::write(&path, good).unwrap();
        let inspected = crate::link_import::inspect_link_file(&path);
        assert!(inspected.valid);
        fs::write(&path, "https://open.qobuz.com/album/external-change").unwrap();
        let captured = inspected.content.unwrap();
        let report = app
            .submit_with_options(captured.clone(), Destination::Downloads, Some(2), true)
            .unwrap();
        assert_eq!(report.accepted, [good]);
        assert_eq!(app.state().settings.output.quality, 4);
        let bookmark_report = app
            .submit_with_options(captured, Destination::Bookmarks, Some(1), true)
            .unwrap();
        assert_eq!(bookmark_report.accepted, [good]);
        let (_, settings, bookmarks, _) =
            Storage::initialize(app.storage.path().unwrap()).unwrap();
        assert_eq!(settings.output.quality, 4);
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks.values().next().unwrap().dto.url, good);
        let duplicates = app
            .submit_with_options(good.into(), Destination::Downloads, None, true)
            .unwrap();
        assert!(duplicates.accepted.is_empty());
        assert_eq!(duplicates.duplicates, [good]);
        app.shutdown().await;
    }
}
