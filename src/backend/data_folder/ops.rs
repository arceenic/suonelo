use super::{MountedStorage, StorageReadiness, busy_error};
use crate::{
    app::App,
    error::{AppError, Result},
    locations::{BootstrapConfig, DataFolderMode, validate_reachable_custom_path},
    platform::{
        fs_kind::{FsKind, SessionLock},
        paths::{ensure_data_dir, is_reparse_or_symlink, profile_error},
    },
    storage::{JournalPolicy, Storage},
};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) enum StartupPlan {
    NeedsChoice,
    Local {
        mode: DataFolderMode,
        app_root: PathBuf,
        data_dir: PathBuf,
        adopt_config: Option<BootstrapConfig>,
    },
    Custom {
        data_dir: PathBuf,
    },
}

pub(crate) fn plan_startup(local_root: &Path) -> Result<StartupPlan> {
    if let Some(config) = BootstrapConfig::load(local_root)? {
        return Ok(match config.mode {
            DataFolderMode::AppData => StartupPlan::Local {
                mode: DataFolderMode::AppData,
                app_root: local_root.to_owned(),
                data_dir: local_root.join("data"),
                adopt_config: None,
            },
            DataFolderMode::LegacyPortable => {
                let root = resolve_legacy_root_or_local(local_root);
                StartupPlan::Local {
                    mode: DataFolderMode::LegacyPortable,
                    data_dir: root.join("data"),
                    app_root: root,
                    adopt_config: None,
                }
            }
            DataFolderMode::Custom => StartupPlan::Custom {
                data_dir: config.custom_path.ok_or_else(profile_error)?,
            },
        });
    }
    #[cfg(windows)]
    if let Some(portable_root) = crate::platform::paths::legacy_portable_root() {
        return Ok(StartupPlan::Local {
            mode: DataFolderMode::LegacyPortable,
            data_dir: portable_root.join("data"),
            app_root: portable_root,
            adopt_config: Some(BootstrapConfig::legacy_portable()),
        });
    }
    if local_root.join("data").join("suonelo.sqlite3").is_file() {
        return Ok(StartupPlan::Local {
            mode: DataFolderMode::AppData,
            app_root: local_root.to_owned(),
            data_dir: local_root.join("data"),
            adopt_config: Some(BootstrapConfig::app_data()),
        });
    }
    Ok(StartupPlan::NeedsChoice)
}

fn resolve_legacy_root_or_local(local_root: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        return dunce::canonicalize(&dir).unwrap_or(dir);
    }
    local_root.to_owned()
}

pub(super) fn resolve_selection(
    local_root: &Path,
    mode: DataFolderMode,
    custom_path: Option<String>,
) -> Result<(PathBuf, BootstrapConfig)> {
    match mode {
        DataFolderMode::AppData => Ok((local_root.join("data"), BootstrapConfig::app_data())),
        DataFolderMode::Custom => {
            let trimmed = custom_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::invalid("storage", "Choose a folder or enter its path to continue.")
                })?;
            let path = PathBuf::from(trimmed);
            let config = BootstrapConfig::custom(path.clone())?;
            Ok((path, config))
        }
        DataFolderMode::LegacyPortable => Err(AppError::invalid(
            "storage",
            "Legacy portable folders cannot be selected manually.",
        )),
    }
}

pub(super) fn open_storage_blocking(
    mode: DataFolderMode,
    data_dir: &Path,
    create_if_missing: bool,
) -> Result<MountedStorage> {
    if mode == DataFolderMode::Custom {
        if create_if_missing {
            verify_reachable_and_prepare_custom(data_dir)?;
        } else {
            verify_existing_custom(data_dir)?;
        }
    } else {
        ensure_data_dir(data_dir, false)?;
    }
    let fs_kind = FsKind::detect(data_dir);
    let lock = SessionLock::acquire_with(data_dir, fs_kind, profile_error)?;
    #[cfg(not(target_os = "macos"))]
    let db_path = crate::profile_migration::prepare(data_dir)?;
    #[cfg(target_os = "macos")]
    let db_path = data_dir.join("suonelo.sqlite3");
    let policy = JournalPolicy::from(fs_kind);
    let startup = Storage::initialize_with_startup_state(db_path.clone(), policy)?;
    Ok(MountedStorage {
        storage: startup.storage,
        settings: startup.settings,
        repaired_settings_fields: startup.repaired_settings_fields,
        bookmarks: startup.bookmarks,
        next_bookmark: startup.next_id,
        has_pending_stages: startup.has_pending_stages,
        lock,
        readiness: StorageReadiness::Ready {
            mode,
            data_dir: data_dir.to_owned(),
            is_remote: fs_kind.is_remote(),
        },
        db_path,
        policy,
    })
}

pub(super) struct RelocatedMount {
    pub(super) storage: Storage,
    pub(super) dest_db: PathBuf,
    pub(super) policy: JournalPolicy,
    pub(super) lock: SessionLock,
    pub(super) readiness: StorageReadiness,
}

pub(super) fn relocate_blocking(
    app: &App,
    mode: DataFolderMode,
    current_dir: &Path,
    target_dir: &Path,
    config: &BootstrapConfig,
) -> Result<Option<RelocatedMount>> {
    if mode == DataFolderMode::Custom {
        verify_reachable_and_prepare_custom(target_dir)?;
    } else {
        ensure_data_dir(target_dir, false)?;
    }
    if same_directory(current_dir, target_dir) {
        return Ok(None);
    }
    if app.state().queue.active() {
        return Err(busy_error());
    }
    let fs_kind = FsKind::detect(target_dir);
    let policy = JournalPolicy::from(fs_kind);
    let lock = SessionLock::acquire_with(target_dir, fs_kind, profile_error)?;
    let staged = target_dir.join("suonelo.sqlite3.relocating");
    let _ = fs::remove_file(&staged);
    app.storage.checkpoint_and_copy_to(&staged)?;
    verify_sqlite_integrity(&staged)?;
    let dest_db = target_dir.join("suonelo.sqlite3");
    backup_existing_db(target_dir, &dest_db)?;
    fs::rename(&staged, &dest_db).map_err(|_| profile_error())?;
    let (storage, _, _, _) = Storage::initialize_with_policy(dest_db.clone(), policy)?;
    if app.state().queue.active() {
        return Err(busy_error());
    }
    BootstrapConfig::save(&app.local_root, config)?;
    copy_legacy_vault_if_needed(current_dir, &app.local_root);
    app.debug_log.flush_blocking();
    crate::debug_log::versioning::relocate_logs(current_dir, target_dir)?;
    let readiness = StorageReadiness::Ready {
        mode,
        data_dir: target_dir.to_owned(),
        is_remote: fs_kind.is_remote(),
    };
    Ok(Some(RelocatedMount {
        storage,
        dest_db,
        policy,
        lock,
        readiness,
    }))
}

fn verify_existing_custom(data_dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(data_dir).map_err(|_| {
        AppError::new(
            "data_folder_offline",
            "storage",
            "The selected data folder could not be reached.",
            true,
        )
    })?;
    if is_reparse_or_symlink(&meta) {
        return Err(AppError::invalid(
            "storage",
            "Data folder path cannot be a symbolic link.",
        ));
    }
    if !meta.is_dir() {
        return Err(AppError::invalid(
            "storage",
            "Choose a folder rather than a file.",
        ));
    }
    validate_reachable_custom_path(data_dir)?;
    ensure_data_dir(data_dir, true)
}

fn verify_reachable_and_prepare_custom(data_dir: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    if let Ok(rel) = data_dir.strip_prefix("/Volumes")
        && let Some(std::path::Component::Normal(mount)) = rel.components().next()
        && fs::symlink_metadata(Path::new("/Volumes").join(mount)).is_err()
    {
        return Err(AppError::new(
            "data_folder_offline",
            "storage",
            "The selected volume is not mounted.",
            true,
        ));
    }
    let mut probe = Some(data_dir);
    while let Some(candidate) = probe {
        match fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) && candidate == data_dir {
                    return Err(AppError::invalid(
                        "storage",
                        "Data folder path cannot be a symbolic link.",
                    ));
                }
                if !meta.is_dir() {
                    return Err(AppError::invalid(
                        "storage",
                        "Choose a folder rather than a file.",
                    ));
                }
                validate_reachable_custom_path(data_dir)?;
                return ensure_data_dir(data_dir, true);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => probe = candidate.parent(),
            Err(_) => {
                return Err(AppError::new(
                    "data_folder_offline",
                    "storage",
                    "The selected data folder could not be reached.",
                    true,
                ));
            }
        }
    }
    Err(AppError::new(
        "data_folder_offline",
        "storage",
        "The selected data folder could not be reached.",
        true,
    ))
}

fn verify_sqlite_integrity(path: &Path) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(AppError::database)?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(AppError::database)?;
    let status: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(AppError::database)?;
    if status != "ok" {
        return Err(AppError::invalid(
            "storage",
            "Copied profile database failed integrity validation.",
        ));
    }
    Ok(())
}

fn backup_existing_db(target_dir: &Path, dest_db: &Path) -> Result<()> {
    if !dest_db.exists() {
        return Ok(());
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let from = target_dir.join(format!("suonelo.sqlite3{suffix}"));
        if from.exists() {
            let to = target_dir.join(format!("suonelo.sqlite3.bak-{stamp}{suffix}"));
            fs::rename(&from, &to).map_err(|_| profile_error())?;
        }
    }
    Ok(())
}

fn same_directory(left: &Path, right: &Path) -> bool {
    match (dunce::canonicalize(left), dunce::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => left == right,
    }
}

fn copy_legacy_vault_if_needed(source_dir: &Path, local_root: &Path) {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let src = source_dir.join("credentials.vault");
        let dst = local_root.join("data").join("credentials.vault");
        if src != dst && src.is_file() && !dst.exists() {
            let _ = fs::create_dir_all(local_root.join("data"));
            let _ = fs::copy(src, dst);
        }
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let _ = (source_dir, local_root);
}
