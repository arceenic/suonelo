use crate::{
    error::{AppError, Result},
    platform::paths::is_reparse_or_symlink,
};
use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path},
};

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

pub(super) fn quarantine_corrupt(path: &Path) {
    let backup = path.with_extension("json.corrupt");
    let _ = fs::remove_file(&backup);
    if fs::rename(path, &backup).is_err() {
        let _ = fs::remove_file(path);
    }
}

pub(super) fn is_sensitive_root(path: &Path) -> bool {
    if is_filesystem_root(path) {
        return true;
    }
    let folded = crate::platform::paths::case_folded_key(path);
    #[cfg(windows)]
    {
        let normalized = folded.replace('/', "\\");
        let trimmed = normalized.trim_end_matches('\\');
        let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
        let bytes = stripped.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let tail = stripped[2..].trim_start_matches('\\');
            if tail.is_empty()
                || [
                    "windows",
                    "program files",
                    "program files (x86)",
                    "programdata",
                ]
                .iter()
                .any(|prefix| {
                    tail == *prefix
                        || tail
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('\\'))
                })
            {
                return true;
            }
        }
    }
    #[cfg(unix)]
    {
        let trimmed = folded.trim_end_matches('/');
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
            if trimmed == p
                || trimmed
                    .strip_prefix(&p)
                    .is_some_and(|rest| rest.starts_with('/'))
            {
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
        let _ = Component::RootDir;
        path.parent().is_none()
    }
}
