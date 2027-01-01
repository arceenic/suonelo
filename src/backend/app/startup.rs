use super::{App, AppState, MountedStorage};
use crate::{
    data_folder::{StartupPlan, StorageReadiness, open_storage_blocking, plan_startup},
    error::{AppError, Result},
    locations::{BootstrapConfig, DataFolderMode},
    media::Media,
    qobuz::QobuzClient,
    queue::Queue,
    storage::{Settings, Storage},
    vault::Vault,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, atomic::AtomicBool},
};
use tokio::sync::{Semaphore, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

impl App {
    #[cfg(not(target_os = "macos"))]
    pub fn initialize() -> Result<Arc<Self>> {
        let local_root = crate::platform::paths::local_app_root()?;
        Self::initialize_from_local_root(local_root, None)
    }

    #[cfg(test)]
    pub(crate) fn initialize_root(root: PathBuf) -> Result<Arc<Self>> {
        let qobuz = QobuzClient::new().map_err(|error| AppError::qobuz(error, "network"))?;
        Self::initialize_root_with_qobuz(root, qobuz)
    }

    #[cfg(test)]
    pub(crate) fn initialize_root_with_qobuz(
        root: PathBuf,
        qobuz: QobuzClient,
    ) -> Result<Arc<Self>> {
        let data = root.join("data");
        let mounted = open_storage_blocking(DataFolderMode::AppData, &data)?;
        let vault = Vault::new(data.join("credentials.vault"));
        Self::build_instance_with_qobuz(
            root.clone(),
            root,
            Some(mounted),
            StorageReadiness::NeedsInitialChoice,
            vault,
            None,
            qobuz,
        )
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
        let qobuz = QobuzClient::new().map_err(|error| AppError::qobuz(error, "network"))?;
        Self::build_instance_with_qobuz(
            root,
            local_root,
            mounted,
            fallback_readiness,
            vault,
            pending_startup_custom,
            qobuz,
        )
    }

    fn build_instance_with_qobuz(
        root: PathBuf,
        local_root: PathBuf,
        mounted: Option<MountedStorage>,
        fallback_readiness: StorageReadiness,
        vault: Vault,
        pending_startup_custom: Option<PathBuf>,
        qobuz: QobuzClient,
    ) -> Result<Arc<Self>> {
        let meter = Arc::new(crate::queue::TransferMeter::default());
        let schedule_wake = Arc::new(tokio::sync::Notify::new());
        let (initial_storage, _) = watch::channel(pending_startup_custom.is_none());
        let resolved = resolve_mount_or_pending(&root, &local_root, mounted, fallback_readiness);
        let debug_log = crate::debug_log::DebugLog::new();
        super::mount_debug_log(
            &debug_log,
            &resolved.readiness,
            crate::debug_log::DebugLogConfig {
                enabled: resolved.settings.debug_logging_enabled,
                verbosity: resolved.settings.debug_logging_verbosity,
            },
            &resolved.repaired_settings_fields,
        );
        let qobuz = qobuz.with_debug_log(debug_log.clone());
        let media = resolved.media.with_debug_log(debug_log.clone());
        let player = Arc::new(crate::player::Player::new_with_debug_log(debug_log.clone()));
        meter.set_wake(schedule_wake.clone());
        let app = Arc::new(Self {
            root,
            local_root,
            storage: resolved.storage,
            media,
            qobuz,
            debug_log,
            lyrics_preview: crate::lyrics_preview::LyricsPreviewCache::default(),
            explore_artwork: crate::explore::artwork::ArtworkService::default(),
            player,
            lifecycle: Arc::new(crate::lifecycle::Lifecycle::default()),
            power: Mutex::new(None),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
            meter,
            scheduler_wakes: crate::queue::WakeCounters::default(),
            schedule_wake: schedule_wake.clone(),
            #[cfg(target_os = "linux")]
            vault_operations: tokio::sync::Mutex::new(()),
            data_folder_operations: tokio::sync::Mutex::new(()),
            queue_journal_operations: tokio::sync::Mutex::new(()),
            initial_storage,
            pending_startup_custom: Mutex::new(pending_startup_custom),
            startup_pending_stages: AtomicBool::new(resolved.has_pending_stages),
            bookmark_workers: Semaphore::new(4),
            handle: OnceLock::new(),
            state: Mutex::new(initial_state(
                resolved.settings,
                resolved.bookmarks,
                resolved.next_bookmark,
                vault,
                resolved.lock,
                resolved.readiness,
                schedule_wake,
            )),
        });
        let weak = Arc::downgrade(&app);
        app.player
            .set_pin_cleared_handler(Arc::new(move |cleared_id| {
                if let Some(app) = weak.upgrade()
                    && let Err(err) =
                        crate::player::controls::clear_persisted_pinned_device(&app, cleared_id)
                {
                    app.debug_log.record(
                        crate::debug_log::LogStatus::Warning,
                        crate::debug_log::LogCategory::Settings,
                        crate::debug_log::DebugLogVerbosity::Minimal,
                        "Failed persisting Bluetooth output reset",
                        Some(err.message),
                        None,
                    );
                }
            }));
        let weak_meta = Arc::downgrade(&app);
        app.player
            .set_pin_metadata_handler(Arc::new(move |device_id, name, transport| {
                if let Some(app) = weak_meta.upgrade() {
                    let _ = crate::player::controls::sync_persisted_pinned_metadata(
                        &app, device_id, name, transport,
                    );
                }
            }));
        Ok(app)
    }
}

struct ResolvedMount {
    storage: Storage,
    media: Media,
    settings: Settings,
    repaired_settings_fields: Vec<String>,
    bookmarks: BTreeMap<u64, crate::storage::Bookmark>,
    next_bookmark: u64,
    has_pending_stages: bool,
    lock: Option<crate::platform::fs_kind::SessionLock>,
    readiness: StorageReadiness,
}

fn resolve_mount_or_pending(
    root: &Path,
    local_root: &Path,
    mounted: Option<MountedStorage>,
    fallback_readiness: StorageReadiness,
) -> ResolvedMount {
    match mounted {
        Some(m) => ResolvedMount {
            storage: m.storage,
            media: Media::new_lazy(m.db_path, root.to_owned()),
            settings: m.settings,
            repaired_settings_fields: m.repaired_settings_fields,
            bookmarks: m.bookmarks,
            next_bookmark: m.next_bookmark,
            has_pending_stages: m.has_pending_stages,
            lock: Some(m.lock),
            readiness: m.readiness,
        },
        None => ResolvedMount {
            storage: Storage::pending(),
            media: Media::new_lazy(local_root.join("data/suonelo.sqlite3"), root.to_owned()),
            settings: Settings::default(),
            repaired_settings_fields: Vec::new(),
            bookmarks: BTreeMap::new(),
            next_bookmark: 1,
            has_pending_stages: false,
            lock: None,
            readiness: fallback_readiness,
        },
    }
}

fn initial_state(
    settings: Settings,
    bookmarks: BTreeMap<u64, crate::storage::Bookmark>,
    next_bookmark: u64,
    vault: Vault,
    lock: Option<crate::platform::fs_kind::SessionLock>,
    readiness: StorageReadiness,
    schedule_wake: Arc<tokio::sync::Notify>,
) -> AppState {
    AppState {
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
        queue_restore_pending: false,
        queue_journal_scopes: BTreeSet::new(),
        readiness,
        relocating: false,
        session_lock: lock,
    }
}

fn local_vault(local_root: &Path, legacy_data_dir: Option<&Path>, qa_name: Option<&str>) -> Vault {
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
