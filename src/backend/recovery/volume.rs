use super::Recovery;
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

#[cfg(windows)]
pub(super) fn volume(path: &Path) -> Option<String> {
    windows_volume(path, || std::env::current_dir().ok())
}

#[cfg(windows)]
fn prefix_volume(path: &Path) -> Option<String> {
    use std::path::{Component, Prefix};
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    Some(match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            format!("{}:", char::from(letter).to_ascii_uppercase())
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
            "\\\\{}\\{}",
            server.to_string_lossy().to_lowercase(),
            share.to_string_lossy().to_lowercase()
        ),
        _ => prefix.as_os_str().to_string_lossy().to_lowercase(),
    })
}

#[cfg(windows)]
pub(super) fn windows_volume(path: &Path, cwd: impl FnOnce() -> Option<PathBuf>) -> Option<String> {
    use std::path::Component;
    match path.components().next()? {
        Component::Prefix(_) => prefix_volume(path),
        Component::RootDir => prefix_volume(&cwd()?),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
pub(super) fn volume(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() {
        return None;
    }
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if let Ok(c_path) = std::ffi::CString::new(candidate.as_os_str().as_bytes()) {
            // SAFETY: `libc::statfs` is a C POD struct; zero-initialization is valid.
            let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c_path` is a valid NUL-terminated path and `buf` is writable storage.
            if unsafe { libc::statfs(c_path.as_ptr(), &mut buf) } == 0 {
                // SAFETY: Kernel initializes `f_mntonname` as a NUL-terminated C string in the buffer.
                let mount = unsafe { std::ffi::CStr::from_ptr(buf.f_mntonname.as_ptr()) };
                let text = mount.to_string_lossy();
                if !text.is_empty() {
                    return Some(text.into_owned());
                }
            }
        }
        probe = candidate.parent();
    }
    Some("/".to_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn volume(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    if !path.is_absolute() {
        return None;
    }
    let mut existing = existing_ancestor(path, |p| std::fs::metadata(p).is_ok())?;
    if let Ok(canonical) = std::fs::canonicalize(&existing) {
        existing = canonical;
    }
    unix_mount_point(&existing, |p| std::fs::metadata(p).ok().map(|m| m.dev()))
}

#[cfg(not(any(windows, unix)))]
pub(super) fn volume(path: &Path) -> Option<String> {
    path.is_absolute().then(|| "/".to_owned())
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(super) fn existing_ancestor(path: &Path, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if exists(candidate) {
            return Some(candidate.to_path_buf());
        }
        probe = candidate.parent();
    }
    None
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(super) fn unix_mount_point(
    existing: &Path,
    dev_of: impl Fn(&Path) -> Option<u64>,
) -> Option<String> {
    let target_dev = dev_of(existing)?;
    let mut current = existing;
    while let Some(parent) = current.parent() {
        if parent.as_os_str().is_empty() || parent == current {
            break;
        }
        if dev_of(parent) != Some(target_dev) {
            break;
        }
        current = parent;
    }
    Some(current.to_string_lossy().into_owned())
}

impl Recovery {
    pub(crate) fn block_drive(&self, path: &Path) {
        let Some(key) = volume(path) else {
            return;
        };
        let mut state = self.lock_state();
        state.drives.insert(key);
        self.has_blocked_drives.store(true, Ordering::Release);
    }

    pub fn drive_blocked(&self, path: &Path) -> Option<String> {
        if !self.has_blocked_drives.load(Ordering::Acquire) {
            return None;
        }
        let key = volume(path)?;
        self.lock_state().drives.contains(&key).then_some(key)
    }

    pub fn release_drive(&self, path: &Path) {
        if !self.has_blocked_drives.load(Ordering::Acquire) {
            return;
        }
        let Some(key) = volume(path) else {
            return;
        };
        let removed = {
            let mut state = self.lock_state();
            let removed = state.drives.remove(&key);
            self.has_blocked_drives
                .store(!state.drives.is_empty(), Ordering::Release);
            removed
        };
        if removed {
            self.changed.notify_waiters();
        }
    }
}
