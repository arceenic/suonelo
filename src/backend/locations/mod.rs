mod validate;

pub(crate) use validate::validate_reachable_custom_path;

use crate::{
    error::{AppError, Result},
    platform::{fs_kind::FsKind, paths::is_reparse_or_symlink},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};
use validate::{is_sensitive_root, quarantine_corrupt};

const BOOTSTRAP_FILE: &str = "bootstrap.json";
const BOOTSTRAP_MAX_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedLocation {
    Portable(PathBuf),
    Absolute(PathBuf),
}

impl SavedLocation {
    pub fn new(path: &Path, root: &Path) -> Result<Self> {
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(AppError::invalid(
                "settings",
                "Choose an absolute path without parent directory segments.",
            ));
        }
        let path = if path.exists() {
            let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned());
            // Resolve links before deciding whether a location travels with the portable folder.
            if canonical.starts_with(root) {
                canonical
            } else {
                path.to_owned()
            }
        } else {
            path.to_owned()
        };
        Ok(match path.strip_prefix(root) {
            Ok(relative) => Self::Portable(relative.to_owned()),
            Err(_) => Self::Absolute(path),
        })
    }

    pub fn resolve(&self, root: &Path) -> PathBuf {
        match self {
            Self::Portable(path) => root.join(path),
            Self::Absolute(path) => path.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataFolderMode {
    #[serde(rename = "appdata")]
    AppData,
    #[serde(rename = "custom")]
    Custom,
    #[serde(rename = "legacy_portable")]
    LegacyPortable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapConfig {
    pub mode: DataFolderMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_path: Option<PathBuf>,
}

impl BootstrapConfig {
    pub fn app_data() -> Self {
        Self {
            mode: DataFolderMode::AppData,
            custom_path: None,
        }
    }

    pub fn legacy_portable() -> Self {
        Self {
            mode: DataFolderMode::LegacyPortable,
            custom_path: None,
        }
    }

    pub fn custom(path: PathBuf) -> Result<Self> {
        let config = Self {
            mode: DataFolderMode::Custom,
            custom_path: Some(path),
        };
        config.validate_syntax()?;
        if let Some(ref p) = config.custom_path
            && !FsKind::detect(p).is_remote()
        {
            validate_reachable_custom_path(p)?;
        }
        Ok(config)
    }

    pub fn validate_syntax(&self) -> Result<()> {
        if self.mode != DataFolderMode::Custom {
            return Ok(());
        }
        let path = self
            .custom_path
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                AppError::invalid("storage", "Choose a folder path for custom storage.")
            })?;
        if path.as_os_str().as_encoded_bytes().contains(&0)
            || !path.is_absolute()
            || path.components().any(|part| part == Component::ParentDir)
        {
            return Err(AppError::invalid(
                "storage",
                "Choose an absolute folder path without parent directory segments.",
            ));
        }
        if is_sensitive_root(path) {
            return Err(AppError::invalid(
                "storage",
                "Choose a dedicated folder rather than a system directory.",
            ));
        }
        Ok(())
    }

    pub fn load(local_root: &Path) -> Result<Option<Self>> {
        let path = local_root.join(BOOTSTRAP_FILE);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(AppError::new(
                    "storage",
                    "storage",
                    "Could not inspect the data folder pointer.",
                    true,
                ));
            }
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            return Err(AppError::invalid(
                "storage",
                "Bootstrap pointer must be a regular file.",
            ));
        }
        if meta.len() > BOOTSTRAP_MAX_BYTES {
            quarantine_corrupt(&path);
            return Ok(None);
        }
        let Ok(bytes) = fs::read(&path) else {
            return Err(AppError::new(
                "storage",
                "storage",
                "Could not read the data folder pointer.",
                true,
            ));
        };
        let Ok(mut parsed) = serde_json::from_slice::<Self>(&bytes) else {
            quarantine_corrupt(&path);
            return Ok(None);
        };
        if parsed.mode != DataFolderMode::Custom {
            parsed.custom_path = None;
        }
        if parsed.validate_syntax().is_err() {
            quarantine_corrupt(&path);
            return Ok(None);
        }
        Ok(Some(parsed))
    }

    pub fn save(local_root: &Path, config: &Self) -> Result<()> {
        config.validate_syntax()?;
        if config.mode == DataFolderMode::Custom
            && let Some(ref path) = config.custom_path
            && !FsKind::detect(path).is_remote()
        {
            validate_reachable_custom_path(path)?;
        }
        fs::create_dir_all(local_root).map_err(|_| {
            AppError::new(
                "storage",
                "storage",
                "Could not prepare the local configuration folder.",
                true,
            )
        })?;
        let target = local_root.join(BOOTSTRAP_FILE);
        if fs::symlink_metadata(&target).is_ok_and(|meta| is_reparse_or_symlink(&meta)) {
            return Err(AppError::invalid(
                "storage",
                "Bootstrap pointer cannot be a symbolic link.",
            ));
        }
        let encoded = serde_json::to_vec_pretty(config)
            .map_err(|_| AppError::invalid("storage", "Could not encode data folder config."))?;
        let mut temp = tempfile::Builder::new()
            .prefix("bootstrap.json.")
            .suffix(".tmp")
            .tempfile_in(local_root)
            .map_err(|_| {
                AppError::new(
                    "storage",
                    "storage",
                    "Could not write the data folder configuration.",
                    true,
                )
            })?;
        temp.write_all(&encoded)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|_| {
                AppError::new(
                    "storage",
                    "storage",
                    "Could not flush the data folder configuration.",
                    true,
                )
            })?;
        temp.persist(&target).map_err(|_| {
            AppError::new(
                "storage",
                "storage",
                "Could not save the data folder configuration.",
                true,
            )
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
