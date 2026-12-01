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

pub(crate) fn validate_reachable_custom_path(path: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && is_reparse_or_symlink(&meta)
    {
        return Err(AppError::invalid(
            "storage",
            "Data folder path cannot be a symbolic link.",
        ));
    }
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        match fs::symlink_metadata(candidate) {
            Ok(_) => {
                let canonical = dunce::canonicalize(candidate).map_err(|_| {
                    AppError::invalid("storage", "Could not resolve the selected data folder.")
                })?;
                if is_sensitive_root(&canonical) {
                    return Err(AppError::invalid(
                        "storage",
                        "Choose a dedicated folder rather than a system directory.",
                    ));
                }
                if candidate == path
                    && let Ok(meta) = fs::symlink_metadata(candidate)
                    && is_reparse_or_symlink(&meta)
                {
                    return Err(AppError::invalid(
                        "storage",
                        "Data folder path cannot be a symbolic link.",
                    ));
                }
                return Ok(());
            }
            Err(err) if err.kind() == ErrorKind::NotFound => probe = candidate.parent(),
            Err(_) => {
                return Err(AppError::new(
                    "storage",
                    "storage",
                    "The selected data folder could not be reached.",
                    true,
                ));
            }
        }
    }
    Ok(())
}

fn quarantine_corrupt(path: &Path) {
    let backup = path.with_extension("json.corrupt");
    let _ = fs::remove_file(&backup);
    if fs::rename(path, &backup).is_err() {
        let _ = fs::remove_file(path);
    }
}

fn is_sensitive_root(path: &Path) -> bool {
    if is_filesystem_root(path) {
        return true;
    }
    let folded = crate::platform::paths::case_folded_key(path);
    let trimmed = folded.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
        if let Some(rest) = stripped.get(1..)
            && rest.starts_with(':')
        {
            let tail = rest[2..].trim_start_matches('\\');
            if tail.is_empty()
                || tail == "windows"
                || tail.starts_with(r"windows\")
                || tail == "program files"
                || tail.starts_with(r"program files\")
                || tail == "program files (x86)"
                || tail.starts_with(r"program files (x86)\")
                || tail == "programdata"
                || tail.starts_with(r"programdata\")
            {
                return true;
            }
        }
    }
    #[cfg(unix)]
    {
        for prefix in [
            "/etc",
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/boot",
            "/dev",
            "/proc",
            "/sys",
            "/root",
            "/System",
            "/Library",
            "/Applications",
            "/private/etc",
            "/var/db",
        ] {
            let p = crate::platform::paths::case_folded_text(prefix);
            if trimmed == p || trimmed.starts_with(&format!("{p}/")) {
                return true;
            }
        }
    }
    false
}

fn is_filesystem_root(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let mut comps = path.components();
        match (comps.next(), comps.next(), comps.next()) {
            (Some(Component::Prefix(prefix)), Some(Component::RootDir), None) => {
                matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            }
            (Some(Component::RootDir), None, None) => true,
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        path.parent().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_config_round_trips_all_modes_and_replaces_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let custom_dir = dir.path().join("custom-data");
        fs::create_dir_all(&custom_dir).unwrap();

        for config in [
            BootstrapConfig::app_data(),
            BootstrapConfig::legacy_portable(),
            BootstrapConfig::custom(custom_dir.clone()).unwrap(),
        ] {
            BootstrapConfig::save(dir.path(), &config).unwrap();
            let loaded = BootstrapConfig::load(dir.path()).unwrap().unwrap();
            assert_eq!(loaded, config);
        }

        let json_text = fs::read_to_string(dir.path().join(BOOTSTRAP_FILE)).unwrap();
        assert!(json_text.contains("\"custom\""));
        let serialized_appdata = serde_json::to_string(&BootstrapConfig::app_data()).unwrap();
        assert!(serialized_appdata.contains("\"appdata\""));
        let serialized_legacy =
            serde_json::to_string(&BootstrapConfig::legacy_portable()).unwrap();
        assert!(serialized_legacy.contains("\"legacy_portable\""));

        let leftover_tmp: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmp.is_empty());
    }

    #[test]
    fn rejects_relative_traversal_and_sensitive_roots_and_recovers_corrupt_json() {
        assert!(BootstrapConfig::custom(PathBuf::from("relative/data")).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(BootstrapConfig::custom(dir.path().join("../escape")).is_err());

        #[cfg(windows)]
        {
            assert!(BootstrapConfig::custom(PathBuf::from(r"C:\")).is_err());
            assert!(BootstrapConfig::custom(PathBuf::from(r"C:\Windows\Temp")).is_err());
        }
        #[cfg(unix)]
        {
            assert!(BootstrapConfig::custom(PathBuf::from("/")).is_err());
            assert!(BootstrapConfig::custom(PathBuf::from("/etc/suonelo")).is_err());
        }

        fs::write(dir.path().join(BOOTSTRAP_FILE), b"{not valid json").unwrap();
        assert_eq!(BootstrapConfig::load(dir.path()).unwrap(), None);
        assert!(!dir.path().join(BOOTSTRAP_FILE).exists());
        assert!(dir.path().join("bootstrap.json.corrupt").exists());

        fs::write(
            dir.path().join(BOOTSTRAP_FILE),
            br#"{"mode":"custom","customPath":"relative/path"}"#,
        )
        .unwrap();
        assert_eq!(BootstrapConfig::load(dir.path()).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_to_sensitive_root() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("etc-link");
        std::os::unix::fs::symlink("/etc", &link).unwrap();
        assert!(BootstrapConfig::custom(link).is_err());
    }
}
