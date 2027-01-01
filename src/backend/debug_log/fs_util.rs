use crate::platform::paths::is_reparse_or_symlink;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

pub(super) fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_reparse_or_symlink(&meta) => Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Debug log path cannot be a symbolic link or reparse point.",
        )),
        Ok(_) | Err(_) => Ok(()),
    }
}

pub(super) fn ensure_private_dir(path: &Path) -> io::Result<()> {
    reject_symlink(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        if let Err(err) = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            && err.kind() != ErrorKind::AlreadyExists
        {
            // Remote or mounted filesystems may reject explicit mode 0o700.
            fs::create_dir_all(path)?;
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(path)?;

    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || is_reparse_or_symlink(&meta) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "Debug log directory must be a regular folder.",
        ));
    }
    Ok(())
}

pub(super) fn open_private_append(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

pub(super) fn open_private_write_truncate(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

pub(super) fn open_shared_read(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE keeps concurrent appends,
        // atomic replacements, and log clears non-blocking on Windows.
        opts.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    opts.open(path)
}

pub(super) fn temp_sibling_path(dest: &Path) -> io::Result<PathBuf> {
    let parent = dest.parent().ok_or_else(|| {
        io::Error::new(ErrorKind::InvalidInput, "Destination path has no parent.")
    })?;
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            io::Error::new(ErrorKind::InvalidInput, "Destination path has no filename.")
        })?;
    Ok(parent.join(format!(".{name}.tmp")))
}

pub(super) fn replace_file_atomically(tmp: &Path, dest: &Path) -> io::Result<()> {
    reject_symlink(dest)?;
    #[cfg(windows)]
    {
        match fs::rename(tmp, dest) {
            Ok(()) => Ok(()),
            Err(_) if dest.exists() => {
                fs::remove_file(dest)?;
                fs::rename(tmp, dest)
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(windows))]
    fs::rename(tmp, dest)
}

pub(super) fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_sibling_path(dest)?;
    let write_res = (|| -> io::Result<()> {
        let mut file = open_private_write_truncate(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = replace_file_atomically(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub(super) fn atomic_copy_file(src: &Path, dest: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if !meta.is_file() || is_reparse_or_symlink(&meta) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Source debug log must be a regular file.",
        ));
    }
    let tmp = temp_sibling_path(dest)?;
    let copy_res = (|| -> io::Result<()> {
        let mut input = open_shared_read(src)?;
        let mut output = open_private_write_truncate(&tmp)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()
    })();
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = replace_file_atomically(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub(super) fn next_collision_free_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let primary = dir.join(format!("{stem}.{ext}"));
    if fs::symlink_metadata(&primary).is_err() {
        return primary;
    }
    let mut index = 2u64;
    loop {
        let candidate = dir.join(format!("{stem}-{index}.{ext}"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        index += 1;
    }
}

pub(super) fn file_is_non_empty(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_file() && !is_reparse_or_symlink(&meta) && meta.len() > 0)
}
