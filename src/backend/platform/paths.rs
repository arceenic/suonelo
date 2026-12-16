use crate::error::{AppError, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn case_folded_text(text: &str) -> String {
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text.to_owned()
    }
}

pub fn case_folded_key(path: &Path) -> String {
    case_folded_text(&path.to_string_lossy())
}

pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    // SAFETY: `folder_id` is a valid static `KNOWNFOLDERID`; if `SHGetKnownFolderPath`
    // succeeds it returns a `CoTaskMemAlloc`-allocated null-terminated UTF-16 string
    // freed unconditionally via `CoTaskMemFree`.
    unsafe {
        let value = SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0x4000), None).ok()?;
        let path = value.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(value.0.cast()));
        path
    }
}

#[cfg(windows)]
pub fn music_folder() -> Option<PathBuf> {
    use std::sync::OnceLock;
    use windows::Win32::UI::Shell::FOLDERID_Music;

    static MUSIC_FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    MUSIC_FOLDER
        .get_or_init(|| known_folder_path(&FOLDERID_Music))
        .clone()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn music_folder() -> Option<PathBuf> {
    dirs::audio_dir()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn music_folder() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Music"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn profile_error() -> AppError {
    AppError::new(
        "portable_storage",
        "storage",
        "suonelo needs a writable data folder.",
        true,
    )
}

#[cfg(target_os = "linux")]
pub fn profile_error() -> AppError {
    AppError::new(
        "profile_storage",
        "storage",
        "suonelo needs a writable profile folder in your XDG data directory.",
        true,
    )
}

#[cfg(target_os = "macos")]
pub fn profile_error() -> AppError {
    AppError::new(
        "profile_storage",
        "storage",
        "suonelo needs a writable profile folder in Application Support.",
        true,
    )
}

#[cfg(windows)]
fn known_local_app_data() -> Option<PathBuf> {
    use std::sync::OnceLock;
    use windows::Win32::UI::Shell::FOLDERID_LocalAppData;

    static LOCAL_APP_DATA: OnceLock<Option<PathBuf>> = OnceLock::new();
    LOCAL_APP_DATA
        .get_or_init(|| known_folder_path(&FOLDERID_LocalAppData))
        .clone()
}

#[cfg(windows)]
pub fn local_app_root() -> Result<PathBuf> {
    let base = known_local_app_data().ok_or_else(profile_error)?;
    ensure_local_root_in(&base)
}

#[cfg(windows)]
pub(crate) fn ensure_local_root_in(base: &Path) -> Result<PathBuf> {
    ensure_safe_dir(base)?;
    let root = base.join("suonelo");
    ensure_safe_dir(&root)?;
    let data = root.join("data");
    ensure_safe_dir(&data)?;
    ensure_safe_dir(&data.join("webview"))?;
    dunce::canonicalize(&root).map_err(|_| profile_error())
}

#[cfg(windows)]
pub fn legacy_portable_root() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    legacy_portable_root_in(exe_dir)
}

#[cfg(windows)]
pub(crate) fn legacy_portable_root_in(exe_dir: &Path) -> Option<PathBuf> {
    if is_native_qa_dir(exe_dir) {
        return None;
    }
    let data = exe_dir.join("data");
    let data_meta = fs::symlink_metadata(&data).ok()?;
    if !data_meta.is_dir() || is_reparse_or_symlink(&data_meta) {
        return None;
    }
    let has_db = ["suonelo.sqlite3", "qbdlx.sqlite3"].iter().any(|name| {
        fs::symlink_metadata(data.join(name))
            .is_ok_and(|meta| meta.is_file() && !is_reparse_or_symlink(&meta))
    });
    if !has_db {
        return None;
    }
    dunce::canonicalize(exe_dir).ok()
}

#[cfg(windows)]
fn is_native_qa_dir(path: &Path) -> bool {
    let names: Vec<String> = path
        .components()
        .filter_map(|part| match part {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    names
        .windows(2)
        .any(|pair| pair[0] == "target" && pair[1] == "native-qa")
}

#[cfg(not(target_os = "linux"))]
fn ensure_safe_dir(path: &Path) -> Result<()> {
    match fs::create_dir_all(path) {
        Ok(()) => {}
        Err(_) => return Err(profile_error()),
    }
    let meta = fs::symlink_metadata(path).map_err(|_| profile_error())?;
    if !meta.is_dir() || is_reparse_or_symlink(&meta) {
        return Err(profile_error());
    }
    Ok(())
}

pub fn ensure_data_dir(path: &Path, is_custom: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::DirBuilderExt;
        if is_custom {
            fs::create_dir_all(path).map_err(|_| profile_error())?;
            let meta = fs::symlink_metadata(path).map_err(|_| profile_error())?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(profile_error());
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|_| profile_error())?;
        }
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                use std::os::unix::fs::PermissionsExt;
                let meta = fs::symlink_metadata(path).map_err(|_| profile_error())?;
                if meta.is_dir()
                    && !meta.file_type().is_symlink()
                    && (meta.permissions().mode() & 0o077) == 0
                {
                    return Ok(());
                }
                Err(profile_error())
            }
            Err(_) => Err(profile_error()),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = is_custom;
        ensure_safe_dir(path)
    }
}

#[cfg(target_os = "macos")]
pub struct MacProfile {
    pub root: PathBuf,
    pub qa_name: Option<String>,
}

#[cfg(target_os = "macos")]
pub fn local_app_root() -> Result<PathBuf> {
    let app_root = dirs::data_dir()
        .ok_or_else(profile_error)?
        .join("com.suonelo.desktop");
    let qa_name = qa_profile_name(std::env::args_os().skip(1))?;
    prepare_macos_root(app_root, qa_name).map(|profile| profile.root)
}

#[cfg(target_os = "macos")]
pub fn macos_profile(app: &tauri::App<tauri::Wry>) -> Result<MacProfile> {
    use tauri::Manager;

    let app_root = app.path().app_data_dir().map_err(|_| profile_error())?;
    let qa_name = qa_profile_name(std::env::args_os().skip(1))?;
    prepare_macos_root(app_root, qa_name)
}

#[cfg(target_os = "macos")]
fn prepare_macos_root(app_root: PathBuf, qa_name: Option<String>) -> Result<MacProfile> {
    let root = match &qa_name {
        Some(name) => {
            let qa_root = app_root.join("qa");
            let root = qa_root.join(name);
            for path in [&app_root, &qa_root, &root, &root.join("data")] {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    _ => return Err(profile_error()),
                }
            }
            root
        }
        None => {
            for path in [&app_root, &app_root.join("data")] {
                match fs::symlink_metadata(path) {
                    Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    _ => return Err(profile_error()),
                }
            }
            app_root
        }
    };
    ensure_safe_dir(&root)?;
    ensure_safe_dir(&root.join("data"))?;
    ensure_safe_dir(&root.join("data").join("webview"))?;
    let root = dunce::canonicalize(&root).map_err(|_| profile_error())?;
    Ok(MacProfile { root, qa_name })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn qa_profile_name(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Option<String>> {
    let mut arguments = arguments.into_iter().filter(|argument| {
        argument == "--qa-profile" || argument.as_encoded_bytes().starts_with(b"--qa-profile=")
    });
    let Some(argument) = arguments.next() else {
        return Ok(None);
    };
    let name = argument
        .to_str()
        .and_then(|argument| argument.strip_prefix("--qa-profile="))
        .filter(|name| {
            (1..=40).contains(&name.len())
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        });
    let Some(name) = name.filter(|_| arguments.next().is_none()) else {
        return Err(AppError::invalid(
            "storage",
            "Choose one QA profile name using 1–40 lowercase letters, digits, or hyphens.",
        ));
    };
    Ok(Some(name.to_owned()))
}

#[cfg(target_os = "linux")]
pub fn local_app_root() -> Result<PathBuf> {
    linux_profile()
}

#[cfg(target_os = "linux")]
pub fn linux_profile() -> Result<PathBuf> {
    let base = dirs::data_dir().ok_or_else(profile_error)?;
    let qa_name = qa_profile_name(std::env::args_os().skip(1))?;
    create_linux_profile(&base, qa_name.as_deref())
}

#[cfg(target_os = "linux")]
fn create_linux_profile(base: &Path, qa_name: Option<&str>) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;

    fn profile_directory(path: &Path) -> Result<()> {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
                    Ok(())
                } else {
                    Err(profile_error())
                }
            }
            Err(_) => Err(profile_error()),
        }
    }

    fs::create_dir_all(base).map_err(|_| profile_error())?;
    let app_root = base.join("com.suonelo.desktop");
    profile_directory(&app_root)?;
    let root = if let Some(name) = qa_name {
        let qa_root = app_root.join("qa");
        profile_directory(&qa_root)?;
        let root = qa_root.join(name);
        profile_directory(&root)?;
        root
    } else {
        app_root
    };
    let data = root.join("data");
    profile_directory(&data)?;
    profile_directory(&data.join("webview"))?;
    dunce::canonicalize(root).map_err(|_| profile_error())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn local_root_creates_data_and_webview_directories() {
        let base = tempfile::tempdir().unwrap();
        let root = ensure_local_root_in(base.path()).unwrap();
        assert!(root.join("data").is_dir());
        assert!(root.join("data/webview").is_dir());
        assert_eq!(music_folder(), music_folder());
    }

    #[test]
    fn legacy_portable_adopts_only_exe_data_and_never_native_qa() {
        let dir = tempfile::tempdir().unwrap();
        let exe_dir = dir.path().join("portable");
        fs::create_dir_all(exe_dir.join("data")).unwrap();
        assert!(legacy_portable_root_in(&exe_dir).is_none());

        fs::write(exe_dir.join("data/suonelo.sqlite3"), b"db").unwrap();
        assert_eq!(
            legacy_portable_root_in(&exe_dir).unwrap(),
            dunce::canonicalize(&exe_dir).unwrap()
        );

        let legacy_dir = dir.path().join("legacy");
        fs::create_dir_all(legacy_dir.join("data")).unwrap();
        fs::write(legacy_dir.join("data/qbdlx.sqlite3"), b"db").unwrap();
        assert!(legacy_portable_root_in(&legacy_dir).is_some());

        let qa_dir = dir.path().join("target").join("native-qa");
        fs::create_dir_all(qa_dir.join("data")).unwrap();
        fs::write(qa_dir.join("data/suonelo.sqlite3"), b"qa-db").unwrap();
        assert!(legacy_portable_root_in(&qa_dir).is_none());

        let release_dir = dir.path().join("target").join("release");
        fs::create_dir_all(&release_dir).unwrap();
        assert!(legacy_portable_root_in(&release_dir).is_none());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn profiles_are_private_and_qa_cannot_alias_production() {
        let base = tempfile::tempdir().unwrap();
        let production = create_linux_profile(base.path(), None).unwrap();
        let qa = create_linux_profile(base.path(), Some("smoke-1")).unwrap();
        assert_eq!(qa, production.join("qa/smoke-1"));
        assert_eq!(
            create_linux_profile(base.path(), Some("smoke-1")).unwrap(),
            qa
        );
        for path in [&production, &qa, &qa.join("data/webview")] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o077,
                0
            );
        }
        symlink(&production, production.join("qa/linked")).unwrap();
        assert!(create_linux_profile(base.path(), Some("linked")).is_err());
    }

    #[test]
    fn custom_remote_directory_allows_non_0700_permissions() {
        let base = tempfile::tempdir().unwrap();
        let custom = base.path().join("smb-mount");
        fs::create_dir_all(&custom).unwrap();
        fs::set_permissions(&custom, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_data_dir(&custom, true).is_ok());
    }

    #[test]
    fn qa_profile_accepts_one_safe_name() {
        let parse = |args: &[&str]| qa_profile_name(args.iter().map(std::ffi::OsString::from));
        assert_eq!(
            parse(&["--qa-profile=qa-01"]).unwrap().as_deref(),
            Some("qa-01")
        );
        assert_eq!(parse(&["--unrelated"]).unwrap(), None);
        for args in [
            &["--qa-profile"][..],
            &["--qa-profile="][..],
            &["--qa-profile=../main"][..],
            &["--qa-profile=a", "--qa-profile=b"][..],
        ] {
            assert!(parse(args).is_err());
        }
    }
}
