use super::Managed;
use crate::{
    app::{AppState, BootstrapDto},
    error::Result,
    locations::DataFolderMode,
};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmationRequired {
    pub requires_confirmation: bool,
    pub active_jobs: usize,
    pub queued_jobs: usize,
    pub active_transfers: usize,
}

pub(super) fn close_confirmation(state: &AppState) -> ConfirmationRequired {
    let summary = state.queue.close_summary();
    ConfirmationRequired {
        requires_confirmation: state.settings.confirm_exit_on_pending && summary.pending,
        active_jobs: summary.active_jobs,
        queued_jobs: summary.queued_jobs,
        active_transfers: summary.active_transfers,
    }
}

#[tauri::command]
pub fn request_close(app: Managed<'_>) -> Result<ConfirmationRequired> {
    Ok(close_confirmation(&app.state()))
}

#[tauri::command]
pub async fn select_initial_data_folder(
    app: Managed<'_>,
    mode: DataFolderMode,
    custom_path: Option<String>,
) -> Result<BootstrapDto> {
    crate::data_folder::select_initial(app.inner(), mode, custom_path).await?;
    Ok(app.bootstrap_dto())
}

#[tauri::command]
pub async fn retry_data_folder(app: Managed<'_>) -> Result<BootstrapDto> {
    crate::data_folder::retry(app.inner()).await?;
    Ok(app.bootstrap_dto())
}

#[tauri::command]
pub async fn relocate_data_folder(
    app: Managed<'_>,
    mode: DataFolderMode,
    custom_path: Option<String>,
) -> Result<BootstrapDto> {
    crate::data_folder::relocate(app.inner(), mode, custom_path).await?;
    Ok(app.bootstrap_dto())
}

#[tauri::command]
pub async fn shutdown_session(app: Managed<'_>, handle: AppHandle) -> Result<()> {
    crate::diagnostics::preload::mark(
        "shutdown_started",
        serde_json::json!({"path": "normal-session-shutdown"}),
    );
    app.shutdown().await;
    handle.exit(0);
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AboutLink {
    Project,
    QobuzPrivacy,
}

#[tauri::command]
pub async fn open_about_link(link: AboutLink) -> Result<()> {
    let url = match link {
        AboutLink::Project => "https://github.com/HongYue1/qobuz-cli",
        AboutLink::QobuzPrivacy => "https://www.qobuz.com/us-en/discover/legals/privacy",
    };
    crate::platform::shell::open_url(url).await
}

#[tauri::command]
pub fn preload_frontend_ready(handle: AppHandle) {
    crate::diagnostics::preload::frontend_ready(&handle);
}

#[tauri::command]
pub(crate) fn lifecycle_snapshot(app: Managed<'_>) -> crate::lifecycle::Snapshot {
    app.lifecycle.snapshot()
}

#[tauri::command]
pub(crate) fn application_visibility(app: Managed<'_>, visible: bool) {
    app.set_visible(visible);
}
