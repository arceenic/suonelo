#[cfg(not(target_os = "linux"))]
use super::blocking;
#[cfg(target_os = "linux")]
use super::linux::{LinuxAccountChange, linux_account_change};
use super::{
    AccountConfirmation, PreparedToken, ValidatedAccount, account_changed, saved_token,
    validate_candidate,
};
use crate::{
    app::{App, AppState},
    error::{AppError, Result},
    qobuz::{Credentials, auth::SessionSummary},
    vault::AccountDto,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) async fn reset_vault(app: Arc<App>) -> Result<AccountDto> {
    #[cfg(target_os = "linux")]
    {
        return linux_account_change(app, |_| Ok(LinuxAccountChange::Reset))
            .await?
            .account
            .ok_or_else(account_changed);
    }
    #[cfg(not(target_os = "linux"))]
    blocking(move || {
        let mut state = app.state();
        state.ensure_open()?;
        state.vault.reset()?;
        finish_vault_reset(&app, &mut state)
    })
    .await
}

pub(crate) fn finish_vault_reset(app: &App, state: &mut AppState) -> Result<AccountDto> {
    state.clear_account();
    account_waiting(state, true);
    for bookmark in state.bookmarks.values_mut() {
        bookmark.fingerprint = None;
    }
    let status = state.account_status();
    app.emit_account(status.clone());
    app.debug_log.record(
        crate::debug_log::LogStatus::Info,
        crate::debug_log::LogCategory::Login,
        crate::debug_log::DebugLogVerbosity::Minimal,
        "Account signed out",
        None,
        None,
    );
    app.storage.save_bookmarks(state.bookmarks.values())?;
    crate::explore::clear_cached_feeds(&app.storage);
    Ok(status)
}

pub(crate) fn confirmation(
    state: &AppState,
    candidate: &ValidatedAccount,
) -> Option<AccountConfirmation> {
    let previous = state.vault.account_id();
    if previous.is_some_and(|id| id != candidate.id)
        || (previous.is_none()
            && state.vault.has_saved_credentials()
            && !state.queue.jobs.is_empty())
    {
        Some(AccountConfirmation::Switch)
    } else if state
        .account
        .as_ref()
        .is_some_and(|account| account != &candidate.credentials)
        && state.queue.active()
    {
        Some(AccountConfirmation::Active)
    } else {
        None
    }
}

pub async fn validate_saved_account(app: Arc<App>) -> Result<AccountDto> {
    let Some((input, epoch, cancel)) = begin_saved_validation(&app)? else {
        return Ok(app.state().account_status());
    };
    let result = validate_candidate(&app, &input, &cancel, None).await;
    finish_saved_validation(app, epoch, cancel, result).await
}

fn begin_saved_validation(app: &App) -> Result<Option<(PreparedToken, u64, CancellationToken)>> {
    let mut state = app.state();
    state.ensure_open()?;
    if state.validating || state.account_attempt.is_some() || state.account.is_some() {
        return Ok(None);
    }
    #[cfg(target_os = "linux")]
    if state.vault_write.is_some() {
        return Ok(None);
    }
    let input = saved_token(&state)?;
    state.validating = true;
    state.account_error = None;
    account_waiting(&mut state, false);
    app.emit_account(state.account_status());
    Ok(Some((
        input,
        state.account_epoch,
        state.account_cancel.clone(),
    )))
}

async fn finish_saved_validation(
    app: Arc<App>,
    epoch: u64,
    cancel: CancellationToken,
    result: Result<ValidatedAccount>,
) -> Result<AccountDto> {
    #[cfg(target_os = "linux")]
    {
        let status = linux_account_change(app.clone(), |state| {
            if state.account_epoch != epoch || !state.validating || cancel.is_cancelled() {
                return Err(account_changed());
            }
            let candidate = check_saved_identity(state, result?)?;
            Ok(LinuxAccountChange::Commit {
                candidate,
                confirmed: None,
                attempt: None,
            })
        })
        .await;
        return match status {
            Ok(result) => Ok(result
                .account
                .unwrap_or_else(|| app.state().account_status())),
            Err(error) => {
                let mut state = app.state();
                if state.account_epoch == epoch && !state.closing {
                    app.debug_log.record(
                        if error.retryable {
                            crate::debug_log::LogStatus::Warning
                        } else {
                            crate::debug_log::LogStatus::Error
                        },
                        crate::debug_log::LogCategory::Login,
                        crate::debug_log::DebugLogVerbosity::Minimal,
                        "Saved account validation failed",
                        Some(error.message.clone()),
                        None,
                    );
                    state.validating = false;
                    state.account_error = Some(error.clone());
                    account_waiting(&mut state, false);
                    app.emit_account(state.account_status());
                }
                Err(error)
            }
        };
    }
    #[cfg(not(target_os = "linux"))]
    blocking(move || {
        let _ = cancel;
        let mut state = app.state();
        state.ensure_open()?;
        if state.account_epoch != epoch {
            return Err(account_changed());
        }
        state.validating = false;
        // The saved token itself establishes continuity for legacy vaults. A
        // protected prior ID that disagrees requires explicit manual review.
        let result = result.and_then(|candidate| {
            let candidate = check_saved_identity(&state, candidate)?;
            commit_candidate(&app, &mut state, candidate, None)
        });
        if let Err(error) = &result {
            app.debug_log.record(
                if error.retryable {
                    crate::debug_log::LogStatus::Warning
                } else {
                    crate::debug_log::LogStatus::Error
                },
                crate::debug_log::LogCategory::Login,
                crate::debug_log::DebugLogVerbosity::Minimal,
                "Saved account validation failed",
                Some(error.message.clone()),
                None,
            );
            state.account_error = Some(error.clone());
            account_waiting(&mut state, false);
            app.emit_account(state.account_status());
        }
        result
    })
    .await
}

fn check_saved_identity(state: &AppState, candidate: ValidatedAccount) -> Result<ValidatedAccount> {
    if state
        .vault
        .account_id()
        .is_some_and(|id| id != candidate.id)
    {
        return Err(AppError::new(
            "account_confirmation",
            "account",
            "The saved credentials now identify a different Qobuz account. Retry validation to confirm the switch.",
            false,
        ));
    }
    Ok(candidate)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn commit_candidate(
    app: &Arc<App>,
    state: &mut AppState,
    candidate: ValidatedAccount,
    confirmed: Option<AccountConfirmation>,
) -> Result<AccountDto> {
    let fingerprint = state.vault.save(
        candidate.credentials.clone(),
        candidate.id,
        #[cfg(target_os = "macos")]
        candidate.remember_pair,
    )?;
    Ok(activate_candidate(
        app,
        state,
        candidate.credentials,
        candidate.summary,
        fingerprint,
        confirmed,
    ))
}

pub(crate) fn activate_candidate(
    app: &Arc<App>,
    state: &mut AppState,
    credentials: Credentials,
    summary: SessionSummary,
    fingerprint: String,
    confirmed: Option<AccountConfirmation>,
) -> AccountDto {
    let replaces_live = state
        .account
        .as_ref()
        .is_some_and(|account| account != &credentials);
    if confirmed == Some(AccountConfirmation::Switch) {
        state.queue.shutdown();
        state.queue.reset_idle_pause(app.qobuz.recovery());
    }
    if replaces_live || confirmed == Some(AccountConfirmation::Switch) {
        state.clear_account();
    }
    state.account = Some(credentials);
    state.account_summary = Some(summary);
    state.fingerprint = Some(fingerprint.clone());
    state.queue_journal_scopes.insert(fingerprint.clone());
    app.lifecycle
        .approve_queue(app.lifecycle.snapshot().cycle, state.account_epoch);
    state.account_error = None;
    if replaces_live || confirmed == Some(AccountConfirmation::Switch) || !state.queue.active() {
        account_waiting(state, replaces_live);
    }
    refresh_waiting_bookmarks(app, state);
    if state.queue.jobs.is_empty() {
        spawn_queue_restore(app, state, fingerprint);
    }
    let status = state.account_status();
    if app
        .debug_log
        .allows(crate::debug_log::DebugLogVerbosity::Minimal)
    {
        let mut fields = serde_json::Map::new();
        if let Some(method) = state.account_summary.as_ref().and_then(|s| s.auth_method) {
            fields.insert(
                "authMethod".to_owned(),
                serde_json::Value::String(method.to_owned()),
            );
        }
        if let Some(tier) = state
            .account_summary
            .as_ref()
            .and_then(|s| s.tier_label.as_ref())
        {
            fields.insert(
                "tierLabel".to_owned(),
                serde_json::Value::String(tier.clone()),
            );
        }
        app.debug_log.record(
            crate::debug_log::LogStatus::Info,
            crate::debug_log::LogCategory::Login,
            crate::debug_log::DebugLogVerbosity::Minimal,
            "Account sign-in succeeded",
            None,
            Some(fields),
        );
    }
    app.emit_account(status.clone());
    app.wake_scheduler();
    crate::explore::spawn_prefetch(app.clone(), state);
    status
}

fn refresh_waiting_bookmarks(app: &Arc<App>, state: &mut AppState) {
    const WAITING_PREFIXES: &[&str] = &[
        "Set up a Qobuz account",
        "Validate the Qobuz account",
        "Unlock the vault",
        "Validating saved Qobuz",
        "Retry Qobuz account",
        "Waiting to start",
        "Waiting for the account change",
    ];
    let mut pending = std::mem::take(&mut state.bookmark_refresh);
    pending.extend(
        state
            .bookmarks
            .values()
            .filter(|bookmark| {
                bookmark.fingerprint.is_none()
                    && bookmark.dto.album_name.is_none()
                    && bookmark.dto.reason.as_deref().is_some_and(|reason| {
                        WAITING_PREFIXES.iter().any(|p| reason.starts_with(p))
                    })
            })
            .map(|bookmark| bookmark.dto.id),
    );
    for id in pending {
        app.resolve_bookmark(state, id);
    }
}

fn spawn_queue_restore(app: &Arc<App>, state: &mut AppState, fingerprint: String) {
    state.queue_restore_pending = true;
    let restore_app = app.clone();
    let restore_epoch = state.account_epoch;
    let restore_revision = state.queue.revision();
    app.tasks.spawn(async move {
        restore_app
            .restore_queue(restore_epoch, fingerprint, restore_revision)
            .await;
    });
}

pub(crate) fn account_waiting(state: &mut AppState, cancel_active: bool) {
    let reason = state.waiting_reason();
    state.queue.account_changed(reason, cancel_active);
}
