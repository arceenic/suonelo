use super::{Managed, blocking};
use crate::{
    debug_log::{
        DebugLogExportCountDto, DebugLogExportFilter, DebugLogExportResultDto, DebugLogStatusDto,
    },
    error::Result,
};
use std::path::PathBuf;

#[tauri::command]
pub async fn debug_log_status(app: Managed<'_>) -> Result<DebugLogStatusDto> {
    let app = app.inner().clone();
    blocking(move || Ok(app.debug_log.status())).await
}

#[tauri::command]
pub async fn debug_log_count_export(
    app: Managed<'_>,
    filter: DebugLogExportFilter,
) -> Result<DebugLogExportCountDto> {
    let app = app.inner().clone();
    blocking(move || app.debug_log.count_export(&filter)).await
}

#[tauri::command]
pub async fn debug_log_export(
    app: Managed<'_>,
    filter: DebugLogExportFilter,
    destination_path: String,
) -> Result<DebugLogExportResultDto> {
    let app = app.inner().clone();
    let path = PathBuf::from(destination_path);
    blocking(move || app.debug_log.export_txt(&filter, &path)).await
}

#[tauri::command]
pub async fn debug_log_clear(app: Managed<'_>) -> Result<DebugLogStatusDto> {
    let app = app.inner().clone();
    blocking(move || app.debug_log.clear_master()).await
}
