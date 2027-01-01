use super::{Managed, blocking};
use crate::{
    account::{self, ValidationResult},
    app::App,
    error::{AppError, Result},
    qobuz::auth::AuthPhase,
    vault::{AccountDto, CredentialInput},
};
use std::sync::Arc;
use tauri::ipc::Channel;

pub(super) async fn stop_player_if_active(app: Arc<App>) -> Result<()> {
    blocking(move || {
        app.player.stop_if_active();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn reset_vault(app: Managed<'_>, confirmation: bool) -> Result<AccountDto> {
    if !confirmation {
        return Err(AppError::invalid(
            "vault",
            "Confirm removing the saved Qobuz credentials.",
        ));
    }
    let status = account::reset_vault(app.inner().clone()).await?;
    app.lyrics_preview.clear();
    stop_player_if_active(app.inner().clone()).await?;
    Ok(status)
}

#[cfg(target_os = "linux")]
#[tauri::command]
pub async fn retry_vault_access(
    window: tauri::WebviewWindow,
    app: Managed<'_>,
) -> Result<AccountDto> {
    if window.label() != "main" {
        return Err(AppError::invalid(
            "account",
            "Retry keyring access from the main window.",
        ));
    }
    app.restore_linux_vault(true).await?;
    app.debug_log.record(
        crate::debug_log::LogStatus::Info,
        crate::debug_log::LogCategory::Login,
        crate::debug_log::DebugLogVerbosity::Standard,
        "Retried Linux keyring vault access",
        None,
        None,
    );
    Ok(app.state().account_status())
}

#[tauri::command]
pub async fn validate_credentials(
    app: Managed<'_>,
    attempt: String,
    input: Option<CredentialInput>,
    phase: Channel<AuthPhase>,
) -> Result<ValidationResult> {
    let result = account::validate_credentials(app.inner().clone(), attempt, input, phase).await?;
    if result.account.is_some() {
        app.lyrics_preview.clear();
        stop_player_if_active(app.inner().clone()).await?;
    }
    Ok(result)
}

#[tauri::command]
pub async fn start_email_sign_in(
    window: tauri::WebviewWindow,
    app: Managed<'_>,
    attempt: String,
    phase: Channel<AuthPhase>,
) -> Result<ValidationResult> {
    if window.label() != "main" {
        return Err(AppError::invalid(
            "account",
            "Start Qobuz sign-in from the main window.",
        ));
    }
    let result = account::start_email_sign_in(window, app.inner().clone(), attempt, phase).await?;
    if result.account.is_some() {
        app.lyrics_preview.clear();
        stop_player_if_active(app.inner().clone()).await?;
    }
    Ok(result)
}

#[tauri::command]
pub fn focus_email_sign_in(
    app: tauri::AppHandle,
    state: tauri::State<'_, Arc<App>>,
) -> std::result::Result<(), AppError> {
    account::focus_sign_in_window(&app, state.inner())
}

#[tauri::command]
pub async fn confirm_account_validation(app: Managed<'_>, attempt: String) -> Result<AccountDto> {
    let status = account::confirm_validation(app.inner().clone(), attempt).await?;
    app.lyrics_preview.clear();
    stop_player_if_active(app.inner().clone()).await?;
    Ok(status)
}

#[tauri::command]
pub fn cancel_account_validation(app: Managed<'_>, attempt: String) {
    account::cancel_attempt(&mut app.state(), &attempt);
}

#[tauri::command]
pub fn retry_connection(app: Managed<'_>) -> Result<()> {
    app.retry_connection()?;
    app.debug_log.record(
        crate::debug_log::LogStatus::Info,
        crate::debug_log::LogCategory::Login,
        crate::debug_log::DebugLogVerbosity::Minimal,
        "Retried Qobuz connection",
        None,
        None,
    );
    Ok(())
}
