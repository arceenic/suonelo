#[cfg(target_os = "macos")]
use super::AppPair;
use super::discovery::discovery_unavailable;
use super::{AccessMode, AuthPhase, Candidates, Credentials, SessionSummary, zeroize_replace};
use crate::qobuz::{QobuzError, TokenTransport, parse_positive_id};
use serde_json::Value;
use std::{future::Future, time::Duration};
use zeroize::Zeroize;

pub(super) async fn validation_deadline<T>(
    validate: impl Future<Output = Result<T, QobuzError>>,
) -> Result<T, QobuzError> {
    tokio::time::timeout(Duration::from_secs(45), validate)
        .await
        .map_err(|_| {
            QobuzError::new(
                "validation_timeout",
                "Qobuz validation timed out. Try again shortly.",
                true,
            )
        })?
}

pub(super) fn normalized_credentials(
    mut credentials: Credentials,
) -> Result<Credentials, QobuzError> {
    credentials.access_mode = AccessMode::Unknown;
    for value in [
        &mut credentials.token,
        &mut credentials.app_id,
        &mut credentials.app_secret,
    ] {
        let trimmed = value.trim();
        if trimmed.len() != value.len() {
            let trimmed = trimmed.to_owned();
            value.zeroize();
            *value = trimmed;
        }
    }
    if !valid_token(&credentials.token) {
        return Err(QobuzError::new(
            "invalid_token",
            "Enter a valid Qobuz account token.",
            false,
        ));
    }
    Ok(credentials)
}

pub(super) async fn validate_token<Discover, Verify>(
    input: Credentials,
    retry_reused_pair: bool,
    #[cfg(target_os = "macos")] remembered_pair: Option<&AppPair>,
    mut on_phase: impl FnMut(AuthPhase) + Send,
    discover: impl FnOnce() -> Discover,
    verify: impl Fn(Credentials) -> Verify,
) -> Result<(Credentials, String, SessionSummary), QobuzError>
where
    Discover: Future<Output = Result<Candidates, QobuzError>>,
    Verify: Future<Output = Result<(String, SessionSummary), QobuzError>>,
{
    let mut effective = normalized_credentials(input)?;
    #[cfg(target_os = "macos")]
    let remembered_pair = remembered_pair.filter(|pair| pair.app_id != effective.app_id);
    match (effective.app_id.is_empty(), effective.app_secret.is_empty()) {
        (true, true) => (),
        (false, false) if valid_app_id(&effective.app_id) => {
            on_phase(AuthPhase::VerifyingIdentity);
            match verify(effective.clone()).await {
                Ok((id, summary)) => return Ok((effective, id, summary)),
                Err(error) if retry_reused_pair && app_id_may_be_rejected(&error) => (),
                Err(error) => return Err(error),
            }
        }
        (false, false) => {
            return Err(QobuzError::new(
                "invalid_app_id",
                "Enter a nine-digit Qobuz App ID.",
                false,
            ));
        }
        _ => {
            return Err(QobuzError::new(
                "incomplete_app_pair",
                "Enter both app fields, or clear both for automatic setup.",
                false,
            ));
        }
    }
    on_phase(AuthPhase::DiscoveringBundle);
    let mut candidates = discover().await?;
    #[cfg(target_os = "macos")]
    {
        effective.app_pair_discovered = true;
    }
    zeroize_replace(&mut effective.app_id, &candidates.app_id);
    effective.app_secret.zeroize();
    effective.app_secret = std::mem::take(
        candidates
            .secrets
            .first_mut()
            .ok_or_else(discovery_unavailable)?,
    );
    on_phase(AuthPhase::VerifyingIdentity);
    #[cfg(target_os = "macos")]
    let (id, summary) = match verify(effective.clone()).await {
        Err(error) if app_id_may_be_rejected(&error) => {
            let Some(pair) = remembered_pair.filter(|pair| pair.app_id != effective.app_id) else {
                return Err(error);
            };
            pair.apply_to(&mut effective);
            on_phase(AuthPhase::VerifyingIdentity);
            verify(effective.clone()).await?
        }
        result => result?,
    };
    #[cfg(not(target_os = "macos"))]
    let (id, summary) = verify(effective.clone()).await?;
    Ok((effective, id, summary))
}

fn app_id_may_be_rejected(error: &QobuzError) -> bool {
    matches!(error.code, "invalid_app_id" | "account_rejected")
}

pub(super) fn app_pair_rejected() -> QobuzError {
    #[cfg(target_os = "macos")]
    let (message, retryable) = (
        "Qobuz did not accept the discovered signing material. Try signing in again.",
        false,
    );
    #[cfg(not(target_os = "macos"))]
    let (message, retryable) = (
        "Qobuz rejected automatic app verification. Try signing in again shortly.",
        true,
    );
    QobuzError::new("invalid_app_pair", message, retryable)
}

pub(in crate::qobuz) fn validation_error(error: QobuzError) -> QobuzError {
    let message = match error.code {
        "invalid_app_id" => {
            "Qobuz rejected this App ID. Retry automatic setup or enter app credentials manually."
        }
        "account_rejected" => {
            "Qobuz rejected the token or App ID without identifying which. Retry automatic setup or enter app credentials manually."
        }
        "provider_blocked" => {
            "Qobuz blocked account verification. Check your access on Qobuz and try again."
        }
        "invalid_token" => "Qobuz rejected the account token. Enter a replacement token.",
        "invalid_app_pair" => {
            "Qobuz rejected the app pair. Enter both app fields, or submit the token with both blank to discover a new pair."
        }
        "missing_entitlement" => "This account does not have Qobuz streaming access.",
        "rate_limit" => "Qobuz is limiting requests. Try again after the cooldown.",
        "api_timeout" => "The Qobuz validation request timed out.",
        "network" => "Could not complete the Qobuz validation request. Try again shortly.",
        _ => {
            "Qobuz could not verify these credentials. Check the token and app pair and try again."
        }
    };
    QobuzError::new(error.code, message, error.retryable)
}

pub(crate) fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn valid_app_id(value: &str) -> bool {
    value.len() == 9 && value.bytes().all(|byte| byte.is_ascii_digit())
}

pub(super) fn verified_account_id(account: &Value) -> Result<String, QobuzError> {
    account
        .pointer("/user/id")
        .or_else(|| account.get("id"))
        .and_then(parse_positive_id)
        .ok_or_else(|| QobuzError::invalid_response("Qobuz did not return a verified account ID."))
}

pub(crate) fn parse_session_summary(
    account: &Value,
    transport: TokenTransport,
    access_mode: AccessMode,
) -> SessionSummary {
    let user = account
        .get("user")
        .filter(|v| v.is_object())
        .unwrap_or(account);
    let auth_method = Some(match transport {
        TokenTransport::HeaderOnly => "email",
        TokenTransport::Query => "token",
    });
    let masked_hint = ["email", "login", "display_name"]
        .iter()
        .filter_map(|field| user.get(*field).and_then(Value::as_str))
        .find_map(mask_identity_hint);
    let tier_label = parse_tier_label(user, access_mode);
    SessionSummary {
        tier_label,
        masked_hint,
        auth_method,
    }
}

fn mask_identity_hint(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if let Some((local, domain)) = trimmed.split_once('@') {
        let (local, domain) = (local.trim(), domain.trim());
        if let Some(first) = local.chars().next()
            && !domain.is_empty()
        {
            return Some(format!("{first}•••@{domain}"));
        }
        return None;
    }
    trimmed.chars().next().map(|first| format!("{first}•••"))
}

fn parse_tier_label(user: &Value, access_mode: AccessMode) -> Option<String> {
    if access_mode == AccessMode::Preview {
        return Some("MP3 previews".to_owned());
    }
    let labels = [
        "/subscription/offer",
        "/credential/label",
        "/credential/parameters/short_label",
        "/credential/parameters/label",
    ]
    .into_iter()
    .filter_map(|ptr| user.pointer(ptr).and_then(Value::as_str))
    .map(|text| text.trim().to_ascii_lowercase())
    .collect::<Vec<_>>();
    if labels.iter().any(|text| text.contains("sublime")) {
        return Some("Sublime".to_owned());
    }
    if labels.iter().any(|text| text.contains("studio")) {
        return Some("Studio".to_owned());
    }
    let hires = user
        .pointer("/credential/parameters/hires_streaming")
        .and_then(Value::as_bool);
    let lossless = user
        .pointer("/credential/parameters/lossless_streaming")
        .and_then(Value::as_bool);
    if hires == Some(true) || lossless == Some(true) {
        return Some("Studio".to_owned());
    }
    if (hires == Some(false) && lossless == Some(false))
        || labels
            .iter()
            .any(|text| text.contains("mp3") || text.contains("preview") || text.contains("free"))
    {
        return Some("MP3 previews".to_owned());
    }
    (access_mode == AccessMode::Full).then(|| "Studio".to_owned())
}
