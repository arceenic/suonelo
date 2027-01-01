mod ops;

pub(crate) use ops::{StartupPlan, plan_startup};

use crate::{
    app::{App, MountedStorage},
    error::{AppError, Result},
    locations::{BootstrapConfig, DataFolderMode},
    platform::fs_kind::FsKind,
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum DataFolderStatus {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "needs_setup")]
    NeedsSetup,
    #[serde(rename = "offline")]
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageReadiness {
    Ready {
        mode: DataFolderMode,
        data_dir: PathBuf,
        is_remote: bool,
    },
    NeedsInitialChoice,
    Offline {
        path: PathBuf,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataFolderDto {
    pub status: DataFolderStatus,
    pub mode: Option<DataFolderMode>,
    pub path: String,
    pub default_app_data_path: String,
    pub is_remote: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl StorageReadiness {
    pub fn dto(&self, local_root: &Path) -> DataFolderDto {
        let default_app_data_path = local_root.join("data").to_string_lossy().into_owned();
        match self {
            Self::Ready {
                mode,
                data_dir,
                is_remote,
            } => DataFolderDto {
                status: DataFolderStatus::Ready,
                mode: Some(*mode),
                path: data_dir.to_string_lossy().into_owned(),
                default_app_data_path,
                is_remote: *is_remote,
                reason: None,
            },
            Self::NeedsInitialChoice => DataFolderDto {
                status: DataFolderStatus::NeedsSetup,
                mode: None,
                path: String::new(),
                default_app_data_path,
                is_remote: false,
                reason: None,
            },
            Self::Offline { path, reason } => DataFolderDto {
                status: DataFolderStatus::Offline,
                mode: Some(DataFolderMode::Custom),
                path: path.to_string_lossy().into_owned(),
                default_app_data_path,
                is_remote: FsKind::detect(path).is_remote(),
                reason: Some(reason.clone()),
            },
        }
    }
}

pub(crate) fn open_storage_blocking(
    mode: DataFolderMode,
    data_dir: &Path,
) -> Result<MountedStorage> {
    ops::open_storage_blocking(mode, data_dir, true)
}

pub(crate) async fn open_startup_custom(app: &Arc<App>, data_dir: PathBuf) {
    let probe_dir = data_dir.clone();
    let result = tokio::task::spawn_blocking(move || {
        ops::open_storage_blocking(DataFolderMode::Custom, &probe_dir, false)
    })
    .await
    .map_err(AppError::task)
    .and_then(|r| r);
    match result {
        Ok(mounted) => {
            app.apply_mounted_storage(mounted, false);
            app.cleanup_startup_stages().await;
            app.wake_scheduler();
        }
        Err(error) => {
            app.state().readiness = StorageReadiness::Offline {
                path: data_dir,
                reason: error.message,
            };
        }
    }
    app.mark_initial_storage_ready();
}

pub async fn select_initial(
    app: &Arc<App>,
    mode: DataFolderMode,
    custom_path: Option<String>,
) -> Result<()> {
    let _op = app.data_folder_operations.lock().await;
    {
        let state = app.state();
        state.ensure_open()?;
        if matches!(state.readiness, StorageReadiness::Ready { .. }) {
            return Err(AppError::invalid(
                "storage",
                "The data folder is already initialized.",
            ));
        }
    }
    let (target_dir, config) = ops::resolve_selection(&app.local_root, mode, custom_path)?;
    let local_root = app.local_root.clone();
    let mounted = tokio::task::spawn_blocking(move || {
        let mounted = ops::open_storage_blocking(mode, &target_dir, true)?;
        BootstrapConfig::save(&local_root, &config)?;
        Ok::<_, AppError>(mounted)
    })
    .await
    .map_err(AppError::task)??;
    app.apply_mounted_storage(mounted, true);
    app.cleanup_startup_stages().await;
    app.wake_scheduler();
    Ok(())
}

pub async fn retry(app: &Arc<App>) -> Result<()> {
    let _op = app.data_folder_operations.lock().await;
    let path = {
        let state = app.state();
        state.ensure_open()?;
        match &state.readiness {
            StorageReadiness::Ready { .. } => return Ok(()),
            StorageReadiness::NeedsInitialChoice => {
                return Err(AppError::invalid(
                    "storage",
                    "Choose a data folder before retrying.",
                ));
            }
            StorageReadiness::Offline { path, .. } => path.clone(),
        }
    };
    let probe = path.clone();
    let result = tokio::task::spawn_blocking(move || {
        ops::open_storage_blocking(DataFolderMode::Custom, &probe, false)
    })
    .await
    .map_err(AppError::task)
    .and_then(|r| r);
    match result {
        Ok(mounted) => {
            app.apply_mounted_storage(mounted, true);
            app.cleanup_startup_stages().await;
            app.wake_scheduler();
            Ok(())
        }
        Err(error) => {
            app.state().readiness = StorageReadiness::Offline {
                path,
                reason: error.message,
            };
            Err(AppError::new(
                "data_folder_offline",
                "storage",
                "The shared drive still can’t be reached. Reconnect it and try again.",
                true,
            ))
        }
    }
}

struct RelocateGuard<'a>(&'a App);

impl Drop for RelocateGuard<'_> {
    fn drop(&mut self) {
        self.0.state().relocating = false;
    }
}

pub async fn relocate(
    app: &Arc<App>,
    mode: DataFolderMode,
    custom_path: Option<String>,
) -> Result<()> {
    let _op = app.data_folder_operations.lock().await;
    let current_dir = {
        let mut state = app.state();
        state.ensure_open()?;
        if state.queue.active() {
            return Err(busy_error());
        }
        let current_dir = match &state.readiness {
            StorageReadiness::Ready { data_dir, .. } => data_dir.clone(),
            _ => {
                return Err(AppError::invalid(
                    "storage",
                    "Open or reconnect your data folder before relocating it.",
                ));
            }
        };
        state.relocating = true;
        current_dir
    };
    let _guard = RelocateGuard(app);
    let (target_dir, config) = ops::resolve_selection(&app.local_root, mode, custom_path)?;
    let app_clone = app.clone();
    let relocated = tokio::task::spawn_blocking(move || {
        ops::relocate_blocking(&app_clone, mode, &current_dir, &target_dir, &config)
    })
    .await
    .map_err(AppError::task)??;
    if let Some(next) = relocated {
        let old_path = current_dir_for_log(&app.state().readiness);
        let new_path = current_dir_for_log(&next.readiness);
        app.apply_relocated_storage(
            next.storage,
            next.dest_db,
            next.policy,
            next.lock,
            next.readiness,
        );
        if app
            .debug_log
            .allows(crate::debug_log::DebugLogVerbosity::Minimal)
        {
            let mut fields = serde_json::Map::new();
            fields.insert("oldPath".to_owned(), serde_json::Value::String(old_path));
            fields.insert("newPath".to_owned(), serde_json::Value::String(new_path));
            app.debug_log.record(
                crate::debug_log::LogStatus::Info,
                crate::debug_log::LogCategory::Settings,
                crate::debug_log::DebugLogVerbosity::Minimal,
                "Data folder relocated",
                None,
                Some(fields),
            );
        }
    }
    Ok(())
}

fn current_dir_for_log(readiness: &StorageReadiness) -> String {
    match readiness {
        StorageReadiness::Ready { data_dir, .. } => data_dir.to_string_lossy().into_owned(),
        _ => "unknown".to_owned(),
    }
}

fn busy_error() -> AppError {
    AppError::new(
        "data_folder_busy",
        "storage",
        "Wait for active downloads to finish before changing the data folder.",
        true,
    )
}

#[cfg(test)]
mod tests;
