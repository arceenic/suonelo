#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]
#![cfg_attr(not(test), warn(clippy::unwrap_used))]

mod account;
mod app;
mod commands;
mod data_folder;
mod debug_log;
mod diagnostics;
mod error;
mod explore;
mod lifecycle;
mod link_import;
mod locations;
mod lyrics_preview;
mod media;
mod net_url;
mod platform;
mod player;
#[cfg(any(not(target_os = "macos"), test))]
mod profile_migration;
mod qobuz;
mod queue;
mod recovery;
mod release_folder;
mod search;
mod storage;
mod vault;

use diagnostics::preload;
#[cfg(target_os = "macos")]
use platform::macos;
#[cfg(target_os = "macos")]
use tauri::WebviewWindowBuilder;
use tauri::{Emitter, Manager, Window, WindowEvent};

fn main() {
    if preload::begin().is_err() {
        return;
    }
    #[cfg(windows)]
    if !platform::windows::check_webview_runtime() {
        platform::show_error(
            "suonelo requires the Microsoft Edge WebView2 Evergreen Runtime. Install it from https://developer.microsoft.com/microsoft-edge/webview2/ and start suonelo again.",
        );
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let state = match app::App::initialize() {
        Ok(state) => state,
        Err(error) => {
            platform::show_error(&error.message);
            return;
        }
    };
    preload::mark("profile_lock_acquired_storage_ready", serde_json::json!({}));
    let builder = explore::artwork::register(tauri::Builder::default())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init());
    #[cfg(not(target_os = "macos"))]
    let builder = builder.manage(state.clone());
    let builder = builder
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            if let Err(error) = setup_macos(app) {
                macos::show_startup_error(app.handle(), error);
            }
            #[cfg(not(target_os = "macos"))]
            setup_desktop(app, &state)?;
            Ok(())
        })
        .on_window_event(handle_window_event)
        .invoke_handler(commands::application_handler!());
    run_builder(builder);
}

#[cfg(not(target_os = "macos"))]
fn setup_desktop(
    app: &mut tauri::App<tauri::Wry>,
    state: &std::sync::Arc<app::App>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let _ = state.handle.set(app.handle().clone());
    state.install_power();
    let window = app
        .config()
        .app
        .windows
        .first()
        .ok_or("Missing main window configuration")?;
    #[cfg(any(windows, target_os = "linux"))]
    let window = &{
        let mut config = window.clone();
        config.title = format!("suonelo v{}", env!("CARGO_PKG_VERSION"));
        config
    };
    preload::build(app, window, &state.local_root)?;
    tauri::async_runtime::spawn(state.clone().start());
    Ok(())
}

fn handle_window_event(window: &Window<tauri::Wry>, event: &WindowEvent) {
    match event {
        WindowEvent::ThemeChanged(theme) if window.label() == "main" => {
            platform::icon::apply_for_window(window, *theme);
        }
        WindowEvent::CloseRequested { api, .. } => {
            if matches!(window.label(), "main" | "startup")
                && let Some(exit) = preload::native_close(window)
            {
                api.prevent_close();
                if exit {
                    window.app_handle().exit(0);
                }
                return;
            }
            if window.label() == "main" {
                api.prevent_close();
                let _ = window.emit("close-requested", ());
            }
        }
        _ => {}
    }
}

fn run_builder(builder: tauri::Builder<tauri::Wry>) {
    #[cfg(not(target_os = "macos"))]
    if builder.run(tauri::generate_context!()).is_err() {
        #[cfg(windows)]
        platform::show_error(
            "suonelo could not open the desktop window. Check that the WebView2 Runtime is usable and the local application data folder is writable.",
        );
        #[cfg(target_os = "linux")]
        platform::show_error(
            "suonelo could not open the desktop window. Check WebKitGTK 4.1, the graphical session, and access to your XDG data directory.",
        );
        #[cfg(not(any(windows, target_os = "linux")))]
        platform::show_error("suonelo could not initialize the desktop runtime.");
    }
    #[cfg(target_os = "macos")]
    match builder.build(tauri::generate_context!()) {
        Ok(app) => app.run(|_, _| {}),
        Err(_) => platform::show_error("suonelo could not initialize the macOS desktop runtime."),
    }
}

#[cfg(target_os = "macos")]
fn setup_macos(app: &mut tauri::App<tauri::Wry>) -> error::Result<()> {
    let profile = platform::paths::macos_profile(app)?;
    let state = app::App::initialize_macos(profile.root, profile.qa_name.as_deref())?;
    let _ = state.handle.set(app.handle().clone());
    state.install_power();
    app.manage(state.clone());
    macos::install_quit_handler(app.handle())?;

    let window = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .ok_or_else(macos::webview_error)?;
    let main_window = WebviewWindowBuilder::from_config(app, window)
        .and_then(|builder| builder.incognito(profile.qa_name.is_some()).build())
        .map_err(|_| macos::webview_error())?;
    platform::icon::apply_initial(&main_window);
    tauri::async_runtime::spawn(state.start());
    Ok(())
}

#[cfg(test)]
mod bench_suite;
