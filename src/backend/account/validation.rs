use super::{PreparedToken, ValidatedAccount, account_changed};
use crate::{
    app::App,
    error::{AppError, Result},
    qobuz::auth::AuthPhase,
};
use tauri::ipc::Channel;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) async fn validate_candidate(
    app: &App,
    input: &PreparedToken,
    cancel: &CancellationToken,
    phase: Option<&Channel<AuthPhase>>,
) -> Result<ValidatedAccount> {
    #[cfg(not(target_os = "macos"))]
    app.qobuz.retry_account_connection(&input.0);
    #[cfg(target_os = "macos")]
    app.qobuz.retry_account_connection(&input.credentials);
    loop {
        if app.lifecycle.wait_awake(cancel).await.is_none() {
            return Err(account_changed());
        }
        let result = validate_candidate_awake(app, input, cancel, phase).await;
        if result
            .as_ref()
            .is_err_and(|error| error.code == "application_suspended")
        {
            continue;
        }
        return result;
    }
}

async fn validate_candidate_awake(
    app: &App,
    input: &PreparedToken,
    cancel: &CancellationToken,
    phase: Option<&Channel<AuthPhase>>,
) -> Result<ValidatedAccount> {
    let admission = app.lifecycle.admission().ok_or_else(|| {
        AppError::new(
            "application_suspended",
            "account",
            "Account validation is waiting for wake.",
            true,
        )
    })?;
    #[cfg(not(target_os = "macos"))]
    let (credentials, retry_reused_pair) = input;
    #[cfg(target_os = "macos")]
    let credentials = &input.credentials;

    let emit = |next: AuthPhase| {
        if app
            .debug_log
            .allows(crate::debug_log::DebugLogVerbosity::Verbose)
        {
            let mut fields = serde_json::Map::new();
            fields.insert(
                "phase".to_owned(),
                serde_json::Value::String(format!("{next:?}")),
            );
            app.debug_log.record(
                crate::debug_log::LogStatus::Info,
                crate::debug_log::LogCategory::Login,
                crate::debug_log::DebugLogVerbosity::Verbose,
                "Account auth phase",
                None,
                Some(fields),
            );
        }
        if let Some(channel) = phase {
            let _ = channel.send(next);
        }
    };
    #[cfg(not(target_os = "macos"))]
    let validation = app
        .qobuz
        .validate_account_with_phase(credentials, *retry_reused_pair, emit);
    #[cfg(target_os = "macos")]
    let validation = app.qobuz.validate_account_with_phase(
        credentials,
        input.retry_reused_pair,
        input.remembered_fallback.as_ref(),
        emit,
    );
    await_validation_result(
        app,
        credentials,
        input,
        cancel,
        &admission.cancel,
        validation,
    )
    .await
}

async fn await_validation_result(
    app: &App,
    credentials: &crate::qobuz::Credentials,
    input: &PreparedToken,
    cancel: &CancellationToken,
    suspend: &CancellationToken,
    validation: impl std::future::Future<
        Output = std::result::Result<
            (
                crate::qobuz::Credentials,
                String,
                crate::qobuz::auth::SessionSummary,
            ),
            crate::qobuz::QobuzError,
        >,
    >,
) -> Result<ValidatedAccount> {
    #[cfg(not(target_os = "macos"))]
    let _ = input;
    tokio::pin!(validation);
    let mut recovery = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(account_changed()),
            _ = suspend.cancelled() => return Err(AppError::new("application_suspended", "account", "Account validation is waiting for wake.", true)),
            result = &mut validation => return result
                .map(|(credentials, id, summary)| ValidatedAccount {
                    credentials,
                    id,
                    summary,
                    #[cfg(target_os = "macos")]
                    remember_pair: input.remember_pair,
                })
                .map_err(|error| AppError::qobuz(error, "account")),
            _ = recovery.tick() => {
                if app.qobuz.recovery_status(Some(credentials)).retry_connection {
                    return Err(AppError::new(
                        "connection_retry_required",
                        "account",
                        "Qobuz is still unavailable. Choose Retry validation to check the connection again.",
                        true,
                    ));
                }
            }
        }
    }
}
