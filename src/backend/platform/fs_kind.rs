use crate::error::{AppError, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const LEASE_TTL: Duration = Duration::from_secs(15);
const LEASE_RENEW: Duration = Duration::from_secs(4);
const GUARD_STALE: Duration = Duration::from_secs(5);
const LEASE_FILE: &str = "session.lease";
const GUARD_FILE: &str = "session.lease.guard";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsKind {
    Local,
    RemoteOrNetwork,
}

impl FsKind {
    pub fn is_remote(self) -> bool {
        matches!(self, Self::RemoteOrNetwork)
    }

    pub fn detect(path: &Path) -> Self {
        detect_os(path)
    }
}

#[cfg(windows)]
fn detect_os(path: &Path) -> FsKind {
    use std::path::{Component, Prefix};
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => FsKind::RemoteOrNetwork,
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive_fs_kind(drive),
            _ => FsKind::Local,
        },
        _ => {
            let text = path.to_string_lossy();
            if text.starts_with(r"\\") || text.starts_with("//") {
                FsKind::RemoteOrNetwork
            } else {
                FsKind::Local
            }
        }
    }
}

#[cfg(windows)]
fn drive_fs_kind(drive: u8) -> FsKind {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
    // SAFETY: `root` is a valid stack-allocated null-terminated UTF-16 drive root string.
    classify_windows_drive_type(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) })
}

#[cfg(any(windows, test))]
fn classify_windows_drive_type(drive_type: u32) -> FsKind {
    if drive_type == 4 {
        FsKind::RemoteOrNetwork
    } else {
        FsKind::Local
    }
}

#[cfg(target_os = "macos")]
fn detect_os(path: &Path) -> FsKind {
    statfs_probe(path, |buf| {
        let bytes: Vec<u8> = buf
            .f_fstypename
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        classify_macos_fs(std::str::from_utf8(&bytes).unwrap_or(""), buf.f_flags)
    })
}

#[cfg(any(target_os = "macos", test))]
fn classify_macos_fs(fstype: &str, flags: u32) -> FsKind {
    const MNT_LOCAL_FLAG: u32 = 0x0000_1000;
    if matches!(
        fstype,
        "smbfs" | "nfs" | "afpfs" | "webdav" | "cifs" | "exfat"
    ) || ((flags & MNT_LOCAL_FLAG) == 0 && !matches!(fstype, "apfs" | "hfs" | "tmpfs" | "devfs"))
    {
        FsKind::RemoteOrNetwork
    } else {
        FsKind::Local
    }
}

#[cfg(target_os = "linux")]
fn detect_os(path: &Path) -> FsKind {
    statfs_probe(path, |buf| {
        classify_linux_fs_type((buf.f_type as u64) & 0xFFFF_FFFF)
    })
}

#[cfg(any(target_os = "linux", test))]
fn classify_linux_fs_type(fs_type: u64) -> FsKind {
    if matches!(
        fs_type,
        0x517B | 0xFF53_4D42 | 0xFE53_4D42 | 0x6969 | 0x6573_5546
    ) {
        FsKind::RemoteOrNetwork
    } else {
        FsKind::Local
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn detect_os(_path: &Path) -> FsKind {
    FsKind::Local
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn statfs_probe(path: &Path, classify: impl Fn(&libc::statfs) -> FsKind) -> FsKind {
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    let mut probe = Some(path);
    while let Some(candidate) = probe {
        if let Ok(c_path) = std::ffi::CString::new(candidate.as_os_str().as_bytes()) {
            let mut buf = MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: `c_path` is a valid NUL-terminated path and `buf` points to writable
            // `statfs` storage.
            if unsafe { libc::statfs(c_path.as_ptr(), buf.as_mut_ptr()) } == 0 {
                // SAFETY: `libc::statfs` returned `0`, guaranteeing `buf` was initialized by the kernel.
                let initialized = unsafe { buf.assume_init() };
                return classify(&initialized);
            }
        }
        probe = candidate.parent();
    }
    FsKind::Local
}

pub struct SessionLock {
    _kind: LockKind,
}

enum LockKind {
    File { _file: File },
    Lease { _lease: LeaseGuard },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LeaseRecord {
    owner: String,
    pid: u32,
    heartbeat_ms: u64,
    ttl_ms: u64,
}

struct LeaseGuard {
    lease_path: PathBuf,
    owner: String,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
            condvar.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if read_lease(&self.lease_path)
            .ok()
            .flatten()
            .is_some_and(|r| r.owner == self.owner)
        {
            let _ = fs::remove_file(&self.lease_path);
        }
    }
}

struct ReclaimGuard(PathBuf);
impl Drop for ReclaimGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl SessionLock {
    pub fn acquire_with(
        data_dir: &Path,
        fs_kind: FsKind,
        io_error: fn() -> AppError,
    ) -> Result<Self> {
        let lock_path = data_dir.join("session.lock");
        if fs::symlink_metadata(&lock_path)
            .is_ok_and(|meta| crate::platform::paths::is_reparse_or_symlink(&meta))
        {
            return Err(io_error());
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|_| io_error())?;
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => {
                if has_active_lease(&data_dir.join(LEASE_FILE), now_ms()) {
                    return Err(session_open_error());
                }
                Ok(Self {
                    _kind: LockKind::File { _file: lock },
                })
            }
            Err(err) if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                Err(session_open_error())
            }
            Err(err) if is_lock_unsupported(&err, fs_kind) => {
                drop(lock);
                let lease = acquire_lease(data_dir, LEASE_TTL, LEASE_RENEW, io_error)?;
                Ok(Self {
                    _kind: LockKind::Lease { _lease: lease },
                })
            }
            Err(_) => Err(io_error()),
        }
    }
}

fn session_open_error() -> AppError {
    AppError::new(
        "session_open",
        "storage",
        "Another instance of suonelo is already using this profile.",
        true,
    )
}

fn is_lock_unsupported(err: &std::io::Error, fs_kind: FsKind) -> bool {
    if err.kind() == ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    #[allow(unreachable_patterns)]
    if matches!(
        err.raw_os_error(),
        Some(libc::ENOLCK | libc::EOPNOTSUPP | libc::ENOSYS | libc::ENOTSUP)
    ) {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(1 | 50 | 120 | 158)) {
        return true;
    }
    fs_kind.is_remote() && err.kind() != ErrorKind::PermissionDenied
}

fn acquire_lease(
    data_dir: &Path,
    ttl: Duration,
    renew: Duration,
    io_error: fn() -> AppError,
) -> Result<LeaseGuard> {
    let lease_path = data_dir.join(LEASE_FILE);
    let _guard = acquire_reclaim_guard(&data_dir.join(GUARD_FILE), io_error)?;
    let now = now_ms();
    if has_active_lease(&lease_path, now) {
        return Err(session_open_error());
    }
    let owner = format!("{}-{}-{}", std::process::id(), now, rand::random::<u64>());
    let record = LeaseRecord {
        owner: owner.clone(),
        pid: std::process::id(),
        heartbeat_ms: now,
        ttl_ms: ttl.as_millis() as u64,
    };
    write_lease_atomic(data_dir, &lease_path, &record, io_error)?;
    drop(_guard);

    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let thread_stop = stop.clone();
    let thread_dir = data_dir.to_owned();
    let thread_lease = lease_path.clone();
    let thread_owner = owner.clone();
    let thread = thread::Builder::new()
        .name("session-lease".into())
        .spawn(move || {
            let (lock, condvar) = &*thread_stop;
            let mut stopped = lock.lock().expect("session lease lock poisoned");
            while !*stopped {
                stopped = condvar
                    .wait_timeout(stopped, renew)
                    .expect("session lease lock poisoned")
                    .0;
                if *stopped
                    || !read_lease(&thread_lease)
                        .ok()
                        .flatten()
                        .is_some_and(|c| c.owner == thread_owner)
                {
                    break;
                }
                let next = LeaseRecord {
                    owner: thread_owner.clone(),
                    pid: std::process::id(),
                    heartbeat_ms: now_ms(),
                    ttl_ms: ttl.as_millis() as u64,
                };
                if write_lease_atomic(&thread_dir, &thread_lease, &next, io_error).is_err() {
                    break;
                }
            }
        })
        .ok();
    Ok(LeaseGuard {
        lease_path,
        owner,
        stop,
        thread,
    })
}

fn acquire_reclaim_guard(guard_path: &Path, io_error: fn() -> AppError) -> Result<ReclaimGuard> {
    for attempt in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(guard_path)
        {
            Ok(_) => return Ok(ReclaimGuard(guard_path.to_owned())),
            Err(err) if err.kind() == ErrorKind::AlreadyExists && attempt == 0 => {
                let stale = fs::metadata(guard_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|mtime| SystemTime::now().duration_since(mtime).ok())
                    .is_some_and(|age| age >= GUARD_STALE);
                if stale && fs::remove_file(guard_path).is_ok() {
                    continue;
                }
                return Err(session_open_error());
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => return Err(session_open_error()),
            Err(_) => return Err(io_error()),
        }
    }
    Err(io_error())
}

fn write_lease_atomic(
    data_dir: &Path,
    lease_path: &Path,
    record: &LeaseRecord,
    io_error: fn() -> AppError,
) -> Result<()> {
    let bytes = serde_json::to_vec(record).map_err(|_| io_error())?;
    let mut temp = tempfile::Builder::new()
        .prefix("session.lease.")
        .suffix(".tmp")
        .tempfile_in(data_dir)
        .map_err(|_| io_error())?;
    temp.write_all(&bytes)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| io_error())?;
    temp.persist(lease_path).map_err(|_| io_error())?;
    Ok(())
}

fn read_lease(lease_path: &Path) -> Result<Option<LeaseRecord>> {
    match fs::read(lease_path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::invalid("storage", err.to_string())),
    }
}

fn has_active_lease(lease_path: &Path, now: u64) -> bool {
    matches!(read_lease(lease_path), Ok(Some(record)) if now <= record.heartbeat_ms.saturating_add(record.ttl_ms))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::profile_error;

    impl SessionLock {
        pub(crate) fn acquire(data_dir: &Path, fs_kind: FsKind) -> Result<Self> {
            Self::acquire_with(data_dir, fs_kind, profile_error)
        }

        fn is_lease(&self) -> bool {
            matches!(self._kind, LockKind::Lease { .. })
        }
    }

    #[test]
    fn classifies_remote_paths_and_local_paths() {
        assert_eq!(classify_windows_drive_type(4), FsKind::RemoteOrNetwork);
        assert_eq!(classify_windows_drive_type(3), FsKind::Local);
        for magic in [0x517B, 0xFF53_4D42, 0xFE53_4D42, 0x6969, 0x6573_5546] {
            assert_eq!(classify_linux_fs_type(magic), FsKind::RemoteOrNetwork);
        }
        assert_eq!(classify_linux_fs_type(0xEF53), FsKind::Local);
        for fstype in ["smbfs", "nfs", "afpfs", "webdav", "exfat"] {
            assert_eq!(classify_macos_fs(fstype, 0), FsKind::RemoteOrNetwork);
        }
        assert_eq!(classify_macos_fs("apfs", 0x1000), FsKind::Local);
        #[cfg(windows)]
        {
            assert_eq!(
                FsKind::detect(Path::new(r"\\nas\share\suonelo")),
                FsKind::RemoteOrNetwork
            );
            assert_eq!(
                FsKind::detect(Path::new(r"\\?\UNC\nas\share\suonelo")),
                FsKind::RemoteOrNetwork
            );
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(FsKind::detect(dir.path()), FsKind::Local);
        }
    }

    #[test]
    fn file_lock_blocks_concurrent_acquisition_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let lock = SessionLock::acquire(dir.path(), FsKind::Local).unwrap();
        assert!(!lock.is_lease());
        assert_eq!(
            SessionLock::acquire(dir.path(), FsKind::Local)
                .err()
                .unwrap()
                .code,
            "session_open"
        );
        drop(lock);
        assert!(SessionLock::acquire(dir.path(), FsKind::Local).is_ok());
    }

    #[test]
    fn lease_fallback_blocks_active_lease_reclaims_expired_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let lease_path = dir.path().join(LEASE_FILE);
        let guard = acquire_lease(
            dir.path(),
            Duration::from_millis(250),
            Duration::from_millis(40),
            profile_error,
        )
        .unwrap();
        assert!(lease_path.exists());
        assert_eq!(
            acquire_lease(
                dir.path(),
                Duration::from_millis(250),
                Duration::from_millis(40),
                profile_error
            )
            .err()
            .unwrap()
            .code,
            "session_open"
        );
        assert_eq!(
            SessionLock::acquire(dir.path(), FsKind::RemoteOrNetwork)
                .err()
                .unwrap()
                .code,
            "session_open"
        );
        drop(guard);
        assert!(!lease_path.exists());

        let stale = LeaseRecord {
            owner: "crashed-owner".into(),
            pid: 999999,
            heartbeat_ms: 1,
            ttl_ms: 100,
        };
        write_lease_atomic(dir.path(), &lease_path, &stale, profile_error).unwrap();
        let reclaimed = acquire_lease(
            dir.path(),
            Duration::from_millis(500),
            Duration::from_millis(100),
            profile_error,
        )
        .unwrap();
        assert_ne!(
            read_lease(&lease_path).unwrap().unwrap().owner,
            "crashed-owner"
        );
        drop(reclaimed);
        assert!(!lease_path.exists());
    }
}
