use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::super::{MediaError, blocking, is_reparse_or_symlink};
use super::CheckCancelled;

pub(super) const STAGE_PREFIX: &str = ".suonelo-stage-";
pub(super) const LEGACY_STAGE_PREFIX: &str = ".qbdlx-stage-"; // Recovery compatibility only.

pub(super) fn normalize_portable_root(path: PathBuf) -> PathBuf {
    dunce::canonicalize(&path).unwrap_or_else(|_| dunce::simplified(&path).to_owned())
}

pub(super) fn encode_location(portable_root: &Path, path: &Path) -> String {
    let simplified_path = dunce::simplified(path);
    let simplified_root = dunce::simplified(portable_root);
    if let Ok(relative) = simplified_path.strip_prefix(simplified_root) {
        encode_subpath("portable", relative)
    } else {
        encode_subpath("external", simplified_path)
    }
}

fn encode_subpath(scope: &str, path: &Path) -> String {
    if let Some(text) = path.to_str() {
        return format!("{scope}:{text}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        format!("{scope}-hex:{}", hex::encode(path.as_os_str().as_bytes()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for unit in units {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        format!("{scope}-w16:{}", hex::encode(bytes))
    }
    #[cfg(not(any(unix, windows)))]
    {
        format!("{scope}:{}", path.to_string_lossy())
    }
}

fn decode_subpath(scope: &str, value: &str) -> Option<(PathBuf, bool)> {
    match scope {
        "portable" => Some((PathBuf::from(value), true)),
        "external" => Some((PathBuf::from(value), false)),
        #[cfg(unix)]
        "portable-hex" | "external-hex" => {
            use std::{ffi::OsString, os::unix::ffi::OsStringExt};
            let bytes = hex::decode(value).ok()?;
            Some((
                PathBuf::from(OsString::from_vec(bytes)),
                scope.starts_with("portable"),
            ))
        }
        #[cfg(windows)]
        "portable-w16" | "external-w16" => {
            use std::{ffi::OsString, os::windows::ffi::OsStringExt};
            let bytes = hex::decode(value).ok()?;
            if bytes.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            Some((
                PathBuf::from(OsString::from_wide(&units)),
                scope.starts_with("portable"),
            ))
        }
        _ => None,
    }
}

pub(super) fn scoped_path(portable_root: &Path, location: &str) -> Option<PathBuf> {
    let (scope, value) = location.split_once(':')?;
    let (path, is_portable) = decode_subpath(scope, value)?;
    if is_portable {
        path.components()
            .all(|part| matches!(part, Component::Normal(_)))
            .then(|| portable_root.join(path))
    } else {
        (path.is_absolute()
            && !path
                .components()
                .any(|part| matches!(part, Component::ParentDir)))
        .then_some(path)
    }
}

pub(super) fn stage_path(portable_root: &Path, location: &str) -> Option<PathBuf> {
    let resolved = scoped_path(portable_root, location)?;
    let name_bytes = resolved.file_name()?.as_encoded_bytes();
    let matches_prefix = name_bytes.starts_with(STAGE_PREFIX.as_bytes())
        || name_bytes.starts_with(LEGACY_STAGE_PREFIX.as_bytes());
    matches_prefix.then_some(resolved)
}

pub(super) fn file_hash(
    path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<String, MediaError> {
    let mut source = fs::File::open(path).map_err(MediaError::disk)?;
    let mut hasher = Sha256::new();
    let mut bytes = vec![0_u8; 128 * 1024];
    loop {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        let read = source.read(&mut bytes).map_err(MediaError::disk)?;
        if read == 0 {
            break;
        }
        hasher.update(&bytes[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(in crate::media) async fn safe_directory(
    root: &Path,
    path: &Path,
) -> Result<PathBuf, MediaError> {
    let root = root.to_owned();
    let path = path.to_owned();
    blocking(move || {
        let outside = || {
            MediaError::new(
                "output_location",
                "The rendered path leaves the selected output folder.",
                false,
            )
        };
        let relative = dunce::simplified(&path)
            .strip_prefix(dunce::simplified(&root))
            .map_err(|_| outside())?;
        let canonical_root = fs::canonicalize(&root).map_err(MediaError::disk)?;
        if !canonical_root.is_dir() {
            return Err(outside());
        }
        let mut current = canonical_root.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(outside());
            };
            current.push(name);
            match fs::create_dir(&current) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(MediaError::disk(error)),
            }
            let info = fs::symlink_metadata(&current).map_err(MediaError::disk)?;
            if !info.is_dir() || is_reparse_or_symlink(&info) {
                return Err(outside());
            }
            current = fs::canonicalize(&current).map_err(MediaError::disk)?;
            if !current.starts_with(&canonical_root) {
                return Err(outside());
            }
        }
        Ok(current)
    })
    .await
}
