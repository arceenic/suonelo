mod commit;
#[cfg(target_os = "linux")]
pub(crate) mod linux;
mod validation;

#[cfg(not(target_os = "linux"))]
use commit::commit_candidate;
#[cfg(target_os = "linux")]
use commit::{account_waiting, activate_candidate, finish_vault_reset};
pub(crate) use commit::{confirmation, reset_vault, validate_saved_account};
#[cfg(target_os = "linux")]
use linux::{LinuxAccountChange, linux_account_change, linux_vault_busy};
use validation::validate_candidate;

#[cfg(target_os = "macos")]
use crate::vault::PreparedToken;
use crate::{
    app::{App, AppState},
    error::{AppError, Result},
    qobuz::{
        Credentials,
        auth::{AuthPhase, SessionSummary},
    },
    vault::{AccountDto, CredentialInput},
};
use serde::Serialize;
use std::sync::Arc;
use tauri::{AppHandle, WebviewWindow, ipc::Channel};
use tokio::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[cfg(not(target_os = "macos"))]
type PreparedToken = (Credentials, bool);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AccountConfirmation {
    Switch,
    Active,
}

pub(crate) struct ValidatedAccount {
    pub(crate) credentials: Credentials,
    pub(crate) id: String,
    pub(crate) summary: SessionSummary,
    #[cfg(target_os = "macos")]
    pub(crate) remember_pair: bool,
}

pub(crate) struct AccountAttempt {
    pub(crate) id: String,
    pub(crate) cancel: CancellationToken,
    pub(crate) expires: Instant,
    pub(crate) sign_in_window: Option<String>,
    pub(crate) pending: Option<(ValidatedAccount, AccountConfirmation)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationResult {
    pub(crate) account: Option<AccountDto>,
    pub(crate) confirmation: Option<AccountConfirmation>,
}

enum FinishedAttempt {
    Confirm(ValidationResult),
    Commit(ValidatedAccount, Box<AccountAttempt>),
}

#[cfg(not(target_os = "linux"))]
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(AppError::task)?
}

pub(crate) async fn validate_credentials(
    app: Arc<App>,
    attempt: String,
    input: Option<CredentialInput>,
    phase: Channel<AuthPhase>,
) -> Result<ValidationResult> {
    let (input, cancel) = {
        let mut state = app.state();
        state.ensure_open()?;
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        state.vault.ensure_loaded()?;
        let input = if let Some(input) = input {
            state.vault.prepare_token(input)?
        } else {
            saved_token(&state)?
        };
        let cancel = begin_attempt(&mut state, &attempt, Duration::from_secs(60))?;
        (input, cancel)
    };
    let result = validate_candidate(&app, &input, &cancel, Some(&phase)).await;
    finish_attempt(app, attempt, result).await
}

pub(crate) async fn start_email_sign_in(
    window: WebviewWindow,
    app: Arc<App>,
    attempt: String,
    phase: Channel<AuthPhase>,
) -> Result<ValidationResult> {
    let cancel = begin_attempt(&mut app.state(), &attempt, Duration::from_secs(420))?;
    let set_window = |label: Option<&str>| {
        let mut state = app.state();
        if let Some(current) = state.account_attempt.as_mut().filter(|a| a.id == attempt) {
            current.sign_in_window = label.map(str::to_owned);
        }
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(account_changed()),
        result = app.qobuz.sign_in_with_email(window, phase, set_window) => result
            .map(|(credentials, id, summary)| ValidatedAccount {
                credentials,
                id,
                summary,
                #[cfg(target_os = "macos")]
                remember_pair: false,
            })
            .map_err(|error| AppError::qobuz(error, "account")),
    };
    finish_attempt(app, attempt, result).await
}

pub(crate) fn focus_sign_in_window(handle: &AppHandle, app: &App) -> Result<()> {
    let label = active_sign_in_window_label(app)?;
    crate::qobuz::hosted::focus_sign_in_window(handle, &label)
        .map_err(|error| AppError::qobuz(error, "account"))
}

fn active_sign_in_window_label(app: &App) -> Result<String> {
    let state = app.state();
    state.ensure_open()?;
    state
        .account_attempt
        .as_ref()
        .and_then(|a| a.sign_in_window.clone())
        .ok_or_else(|| AppError::invalid("account", "No Qobuz sign-in window is currently open."))
}

pub(crate) fn begin_attempt(
    state: &mut AppState,
    attempt: &str,
    lifetime: Duration,
) -> Result<CancellationToken> {
    state.ensure_open()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    state.vault.ensure_loaded()?;
    #[cfg(target_os = "linux")]
    if state.vault_write.is_some() {
        return Err(linux_vault_busy());
    }
    if state.validating || state.account_attempt.is_some() {
        return Err(AppError::invalid(
            "account",
            "A Qobuz validation is already in progress.",
        ));
    }
    if attempt.is_empty() || attempt.len() > 64 {
        return Err(AppError::invalid(
            "account",
            "The Qobuz sign-in attempt is invalid.",
        ));
    }
    let cancel = state.account_cancel.child_token();
    state.account_attempt = Some(AccountAttempt {
        id: attempt.to_owned(),
        cancel: cancel.clone(),
        expires: Instant::now() + lifetime,
        sign_in_window: None,
        pending: None,
    });
    Ok(cancel)
}

async fn finish_attempt(
    app: Arc<App>,
    attempt: String,
    result: Result<ValidatedAccount>,
) -> Result<ValidationResult> {
    #[cfg(target_os = "linux")]
    {
        let owner = app.clone();
        return linux_account_change(app, move |state| {
            Ok(
                match finish_candidate_attempt(&owner, state, &attempt, result)? {
                    FinishedAttempt::Confirm(result) => LinuxAccountChange::Confirmation(result),
                    FinishedAttempt::Commit(candidate, current) => LinuxAccountChange::Commit {
                        candidate,
                        confirmed: None,
                        attempt: Some(*current),
                    },
                },
            )
        })
        .await;
    }
    #[cfg(not(target_os = "linux"))]
    blocking(move || {
        let mut state = app.state();
        state.ensure_open()?;
        match finish_candidate_attempt(&app, &mut state, &attempt, result)? {
            FinishedAttempt::Confirm(result) => Ok(result),
            FinishedAttempt::Commit(candidate, current) => {
                drop(current);
                let account = commit_candidate(&app, &mut state, candidate, None)?;
                Ok(ValidationResult {
                    account: Some(account),
                    confirmation: None,
                })
            }
        }
    })
    .await
}

fn finish_candidate_attempt(
    app: &Arc<App>,
    state: &mut AppState,
    attempt: &str,
    result: Result<ValidatedAccount>,
) -> Result<FinishedAttempt> {
    let mut current = take_attempt(state, attempt)?;
    let candidate = result?;
    let Some(required) = confirmation(state, &candidate) else {
        return Ok(FinishedAttempt::Commit(candidate, Box::new(current)));
    };
    let expires = Instant::now() + Duration::from_secs(120);
    current.expires = expires;
    current.pending = Some((candidate, required));
    let cancel = current.cancel.clone();
    state.account_attempt = Some(current);
    let cleanup = app.clone();
    let attempt = attempt.to_owned();
    app.tasks.spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => (),
            _ = tokio::time::sleep_until(expires) => {
                let mut state = cleanup.state();
                if state.account_attempt.as_ref().is_some_and(|current| current.id == attempt) {
                    state.account_attempt = None;
                }
            }
        }
    });
    Ok(FinishedAttempt::Confirm(ValidationResult {
        account: None,
        confirmation: Some(required),
    }))
}

pub(crate) async fn confirm_validation(app: Arc<App>, attempt: String) -> Result<AccountDto> {
    #[cfg(target_os = "linux")]
    return linux_account_change(app, move |state| {
        let mut current = take_attempt(state, &attempt)?;
        let (candidate, approved) = current.pending.take().ok_or_else(account_changed)?;
        Ok(LinuxAccountChange::Commit {
            candidate,
            confirmed: Some(approved),
            attempt: Some(current),
        })
    })
    .await?
    .account
    .ok_or_else(account_changed);
    #[cfg(not(target_os = "linux"))]
    blocking(move || {
        let mut state = app.state();
        state.ensure_open()?;
        let current = take_attempt(&mut state, &attempt)?;
        let (candidate, approved) = current.pending.ok_or_else(account_changed)?;
        current.cancel.cancel();
        commit_candidate(&app, &mut state, candidate, Some(approved))
    })
    .await
}

pub(crate) fn cancel_attempt(state: &mut AppState, id: &str) {
    #[cfg(target_os = "linux")]
    if let Some(write) = &state.vault_write
        && !write.authorized
        && write.attempt.as_deref() == Some(id)
    {
        write.cancel.cancel();
    }
    if state
        .account_attempt
        .as_ref()
        .is_some_and(|current| current.id == id)
        && let Some(current) = state.account_attempt.take()
    {
        current.cancel.cancel();
    }
}

pub(crate) fn take_attempt(state: &mut AppState, id: &str) -> Result<AccountAttempt> {
    if state
        .account_attempt
        .as_ref()
        .is_none_or(|current| current.id != id)
    {
        return Err(account_changed());
    }
    let attempt = state.account_attempt.take().ok_or_else(account_changed)?;
    if attempt.cancel.is_cancelled() || Instant::now() >= attempt.expires {
        attempt.cancel.cancel();
        return Err(account_changed());
    }
    Ok(attempt)
}

fn saved_token(state: &AppState) -> Result<PreparedToken> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    state.vault.ensure_loaded()?;
    let credentials = state.vault.credentials().cloned().ok_or_else(|| {
        state
            .vault
            .load_error()
            .cloned()
            .unwrap_or_else(|| AppError::invalid("account", "Enter your Qobuz token."))
    })?;
    #[cfg(not(target_os = "macos"))]
    let input = (credentials, false);
    #[cfg(target_os = "macos")]
    let input = PreparedToken {
        credentials,
        ..PreparedToken::default()
    };
    Ok(input)
}

pub(crate) fn account_changed() -> AppError {
    AppError::new(
        "account_changed",
        "account",
        "The account changed during validation. Validate the current credentials.",
        true,
    )
}

#[cfg(all(test, windows))]
mod tests;
