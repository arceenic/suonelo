use crate::error::{AppError, Result};
use std::path::Path;

#[cfg(windows)]
struct ComApartmentGuard {
    initialized: bool,
}

#[cfg(windows)]
impl ComApartmentGuard {
    fn enter_sta() -> Self {
        use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
        };
        // SAFETY: Initializing STA COM on the current worker thread for ShellExecuteW.
        // Only `S_OK` / `S_FALSE` balance with `CoUninitialize`; `RPC_E_CHANGED_MODE`
        // indicates COM is already initialized on this thread in another mode.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self {
            initialized: hr == S_OK || hr == S_FALSE || hr.is_ok() && hr != RPC_E_CHANGED_MODE,
        }
    }
}

#[cfg(windows)]
impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: Balances a successful `S_OK` / `S_FALSE` `CoInitializeEx` on this thread.
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    }
}

#[cfg(windows)]
fn shell_open(target: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::{PCWSTR, w},
    };
    let _com = ComApartmentGuard::enter_sta();
    let wide: Vec<u16> = target.encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a valid null-terminated UTF-16 target path or HTTPS URL,
    // STA COM is initialized for this call when available, and `w!("open")` is static.
    let opened = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    opened.0 as isize > 32
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn open_folder_sync(
    folder: &Path,
    missing_message: &'static str,
    error_message: &'static str,
) -> Result<()> {
    if !folder.is_dir() {
        return Err(AppError::invalid("queue", missing_message));
    }
    #[cfg(windows)]
    if shell_open(dunce::simplified(folder).as_os_str()) {
        return Ok(());
    }
    #[cfg(not(windows))]
    let _ = error_message;
    Err(AppError::new("open_folder", "queue", error_message, true))
}

#[cfg(target_os = "linux")]
pub fn open_folder_sync(
    folder: &Path,
    missing_message: &'static str,
    error_message: &'static str,
) -> Result<()> {
    use gio::prelude::FileExt;

    if !folder.is_absolute() || !folder.is_dir() {
        return Err(AppError::invalid("queue", missing_message));
    }
    let uri = gio::File::for_path(folder).uri();
    open_linux_uri_sync(&uri, "open_folder", "queue", error_message)
}

#[cfg(target_os = "linux")]
pub fn open_linux_uri_sync(
    uri: &str,
    code: &'static str,
    scope: &'static str,
    message: &'static str,
) -> Result<()> {
    gio::AppInfo::launch_default_for_uri(uri, None::<&gio::AppLaunchContext>)
        .map_err(|_| AppError::new(code, scope, message, true))
}

#[cfg(target_os = "macos")]
async fn open_with_macos(
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    code: &'static str,
    scope: &'static str,
    message: &'static str,
) -> Result<()> {
    use std::{process::Stdio, time::Duration};
    let status = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("/usr/bin/open")
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
    if matches!(status, Ok(Ok(status)) if status.success()) {
        return Ok(());
    }
    Err(AppError::new(code, scope, message, true))
}

#[cfg(target_os = "macos")]
pub async fn open_folder(folder: &Path) -> Result<()> {
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(AppError::invalid(
            "queue",
            "The saved release folder is missing or inaccessible.",
        ));
    }
    open_with_macos(
        [
            std::ffi::OsStr::new("-a"),
            std::ffi::OsStr::new("Finder"),
            std::ffi::OsStr::new("--"),
            folder.as_os_str(),
        ],
        "open_folder",
        "queue",
        "Finder could not open the saved release folder.",
    )
    .await
}

#[cfg(target_os = "macos")]
pub async fn reveal_file(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(AppError::invalid(
            "queue",
            "The recorded conflicting file is unavailable.",
        ));
    }
    open_with_macos(
        [
            std::ffi::OsStr::new("-R"),
            std::ffi::OsStr::new("--"),
            path.as_os_str(),
        ],
        "open_folder",
        "queue",
        "Finder could not reveal the conflicting file.",
    )
    .await
}

pub async fn open_url(url: &'static str) -> Result<()> {
    if crate::net_url::parse_https_url(url).is_none() {
        return Err(AppError::invalid(
            "application",
            "Only HTTPS web links can be opened.",
        ));
    }
    #[cfg(target_os = "macos")]
    return open_with_macos(
        ["--", url],
        "open_link",
        "application",
        "Could not open the selected website.",
    )
    .await;
    #[cfg(target_os = "linux")]
    return tokio::task::spawn_blocking(move || {
        open_linux_uri_sync(
            url,
            "open_link",
            "application",
            "Could not open the selected website.",
        )
    })
    .await
    .map_err(|_| AppError::invalid("application", "The desktop operation was interrupted."))?;
    #[cfg(windows)]
    {
        let opened = tokio::task::spawn_blocking(move || shell_open(std::ffi::OsStr::new(url)))
            .await
            .map_err(|_| {
                AppError::invalid("application", "The desktop operation was interrupted.")
            })?;
        if opened {
            return Ok(());
        }
        Err(AppError::new(
            "open_link",
            "application",
            "Could not open the selected website.",
            true,
        ))
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = url;
        Err(AppError::new(
            "open_link",
            "application",
            "Could not open the selected website.",
            true,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn open_url_rejects_non_https_schemes() {
        assert_eq!(
            open_url("http://example.com").await.unwrap_err().code,
            "invalid_input"
        );
        assert_eq!(
            open_url("file:///C:/Windows/System32/calc.exe")
                .await
                .unwrap_err()
                .code,
            "invalid_input"
        );
    }

    #[cfg(windows)]
    #[test]
    fn com_apartment_guard_handles_sta_and_preexisting_mta_threads() {
        let guard = ComApartmentGuard::enter_sta();
        drop(guard);

        let handle = std::thread::spawn(|| {
            use windows::Win32::System::Com::{
                COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
            };
            // SAFETY: Entering MTA on a fresh test thread and cleaning up if S_OK/S_FALSE.
            let mta = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let guard = ComApartmentGuard::enter_sta();
            assert!(!guard.initialized);
            drop(guard);
            if mta.is_ok() {
                // SAFETY: Balances the MTA `CoInitializeEx` on this test thread.
                unsafe { CoUninitialize() };
            }
        });
        handle.join().unwrap();
    }
}
