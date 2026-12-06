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
    tokio::pin!(validation);
    let mut recovery = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(account_changed()),
            _ = admission.cancel.cancelled() => return Err(AppError::new("application_suspended", "account", "Account validation is waiting for wake.", true)),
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
