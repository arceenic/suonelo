//! System-theme adaptive desktop window and Dock icon management.

#[cfg(not(target_os = "macos"))]
use std::sync::OnceLock;
#[cfg(not(target_os = "macos"))]
use tauri::image::Image;
use tauri::{Theme, WebviewWindow, Window};

#[cfg(not(target_os = "macos"))]
const LIGHT_ICON_PNG: &[u8] = include_bytes!("../../icons/icon-light.png");
#[cfg(not(target_os = "macos"))]
const DARK_ICON_PNG: &[u8] = include_bytes!("../../icons/icon-dark.png");

#[cfg(target_os = "macos")]
const MACOS_LIGHT_ICON_PNG: &[u8] = include_bytes!("../../icons/icon-macos-light.png");
#[cfg(target_os = "macos")]
const MACOS_DARK_ICON_PNG: &[u8] = include_bytes!("../../icons/icon-macos-dark.png");

#[cfg(not(target_os = "macos"))]
struct DecodedIcon {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
}

#[cfg(not(target_os = "macos"))]
static LIGHT_DECODED: OnceLock<Option<DecodedIcon>> = OnceLock::new();
#[cfg(not(target_os = "macos"))]
static DARK_DECODED: OnceLock<Option<DecodedIcon>> = OnceLock::new();

#[cfg(not(target_os = "macos"))]
fn decode_png(bytes: &[u8]) -> Option<DecodedIcon> {
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?;
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(DecodedIcon {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

#[cfg(not(target_os = "macos"))]
fn icon_for_theme(theme: Theme) -> Option<Image<'static>> {
    let cell = match theme {
        Theme::Dark => &DARK_DECODED,
        _ => &LIGHT_DECODED,
    };
    let bytes = match theme {
        Theme::Dark => DARK_ICON_PNG,
        _ => LIGHT_ICON_PNG,
    };
    let decoded = cell.get_or_init(|| decode_png(bytes)).as_ref()?;
    Some(Image::new(
        decoded.rgba.as_slice(),
        decoded.width,
        decoded.height,
    ))
}

/// Applies the initial OS-theme icon right after creating the main desktop window.
pub(crate) fn apply_initial(window: &WebviewWindow) {
    let theme = window.theme().unwrap_or(Theme::Light);
    apply_webview(window, theme);
}

/// Updates the main desktop window/Dock icon when the OS system theme changes.
pub(crate) fn apply_for_window(window: &Window, theme: Theme) {
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(icon) = icon_for_theme(theme) {
            let _ = window.set_icon(icon);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        apply_macos_dock_icon(theme);
    }
}

fn apply_webview(window: &WebviewWindow, theme: Theme) {
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(icon) = icon_for_theme(theme) {
            let _ = window.set_icon(icon);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        apply_macos_dock_icon(theme);
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_major_version(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse::<u32>().ok()
}

#[cfg(target_os = "macos")]
fn has_native_adaptive_catalog() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(contents_dir) = exe.parent().and_then(|macos_dir| macos_dir.parent()) else {
        return false;
    };
    if !contents_dir.join("Resources").join("Assets.car").is_file() {
        return false;
    }
    macos_product_major_version().is_some_and(|major| major >= 26)
}

#[cfg(target_os = "macos")]
fn macos_product_major_version() -> Option<u32> {
    let mut buf = [0u8; 64];
    let mut len = buf.len();
    // SAFETY: `c"kern.osproductversion"` is a valid NUL-terminated sysctl name and
    // `buf`/`len` point to writable stack storage bounded by `buf.len()`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    let slice = &buf[..len.min(buf.len())];
    let text = std::str::from_utf8(slice).ok()?.trim_end_matches('\0');
    parse_macos_major_version(text)
}

#[cfg(target_os = "macos")]
fn apply_macos_dock_icon(theme: Theme) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    // On macOS 26+ with a compiled Assets.car, let the system render native Light, Dark,
    // and Tinted/Liquid Glass appearances without overriding `applicationIconImage`.
    if has_native_adaptive_catalog() {
        return;
    }
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let bytes = match theme {
        Theme::Dark => MACOS_DARK_ICON_PNG,
        _ => MACOS_LIGHT_ICON_PNG,
    };
    let data = NSData::with_bytes(bytes);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    // SAFETY: Executed on the main thread (verified by `MainThreadMarker`) with a valid `NSImage`.
    unsafe {
        app.setApplicationIconImage(Some(&image));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macos_major_version_strings() {
        assert_eq!(parse_macos_major_version("26.0"), Some(26));
        assert_eq!(parse_macos_major_version("15.3.1"), Some(15));
        assert_eq!(parse_macos_major_version("13.0\n"), Some(13));
        assert_eq!(parse_macos_major_version(""), None);
        assert_eq!(parse_macos_major_version("invalid"), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn embedded_light_and_dark_icons_decode_with_distinct_palettes() {
        let light = icon_for_theme(Theme::Light).expect("light desktop icon decodes");
        let dark = icon_for_theme(Theme::Dark).expect("dark desktop icon decodes");
        assert_eq!((light.width(), light.height()), (256, 256));
        assert_eq!((dark.width(), dark.height()), (256, 256));
        assert_ne!(light.rgba(), dark.rgba());
        // Top-left corner pixel stays transparent on rounded icon silhouette.
        assert_eq!(light.rgba()[3], 0);
        assert_eq!(dark.rgba()[3], 0);
    }
}
