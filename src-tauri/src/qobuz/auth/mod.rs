mod discovery;
mod probe;
#[cfg(test)]
mod tests;
pub mod token_extract;

use discovery::discovery_unavailable;
pub(super) use discovery::{exchange_key, parse_player_bundle};
#[cfg(test)]
use probe::{PROBE_TRACK, SIGNING_PROBE_LIMIT};
use probe::{
    SigningProbe, SigningProbes, alternate_track_ids, probe_candidate, signing_inconclusive,
    validation_interrupted, verify_discovered_offer,
};
pub use token_extract::extract_token_input;

use super::{QobuzClient, QobuzError, TokenTransport, parse_positive_id, zeroize_replace};
use crate::recovery::RetryBudget;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{future::Future, time::Duration};
use zeroize::Zeroize;
#[cfg(target_os = "macos")]
use zeroize::ZeroizeOnDrop;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessMode {
    #[default]
    Unknown,
    Full,
    Preview,
}

impl AccessMode {
    pub fn is_preview(self) -> bool {
        self == Self::Preview
    }

    pub(crate) fn allows_preview_selection(self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self != Self::Full
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.is_preview()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthPhase {
    DiscoveringBundle,
    PreparingOauth,
    WaitingForBrowser,
    ExchangingCode,
    VerifyingIdentity,
    ProbingStream,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub tier_label: Option<String>,
    pub masked_hint: Option<String>,
    pub auth_method: Option<&'static str>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "linux", serde(deny_unknown_fields))]
pub struct Credentials {
    pub token: String,
    #[serde(default)]
    pub app_id: String,
    #[serde(default)]
    pub app_secret: String,
    #[serde(default, skip_serializing_if = "TokenTransport::is_query")]
    pub transport: TokenTransport,
    #[serde(skip)]
    pub access_mode: AccessMode,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub app_pair_discovered: bool,
}

#[cfg(target_os = "macos")]
impl Credentials {
    pub(crate) fn has_token_app_pair(&self) -> bool {
        self.transport == TokenTransport::Query
            && valid_app_id(self.app_id.trim())
            && !self.app_secret.trim().is_empty()
    }
}

#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ZeroizeOnDrop)]
pub(crate) struct AppPair {
    app_id: String,
    secret: String,
}

#[cfg(target_os = "macos")]
impl AppPair {
    pub(crate) fn from_token_credentials(credentials: &Credentials) -> Option<Self> {
        credentials.has_token_app_pair().then(|| Self {
            app_id: credentials.app_id.trim().to_owned(),
            secret: credentials.app_secret.trim().to_owned(),
        })
    }

    pub(crate) fn matches(&self, credentials: &Credentials) -> bool {
        self.app_id == credentials.app_id.trim() && self.secret == credentials.app_secret.trim()
    }

    pub(crate) fn is_complete(&self) -> bool {
        valid_app_id(&self.app_id) && !self.secret.trim().is_empty()
    }

    fn apply_to(&self, credentials: &mut Credentials) {
        zeroize_replace(&mut credentials.app_id, &self.app_id);
        zeroize_replace(&mut credentials.app_secret, &self.secret);
        credentials.app_pair_discovered = false;
    }
}

impl Drop for Credentials {
    fn drop(&mut self) {
        self.token.zeroize();
        self.app_id.zeroize();
        self.app_secret.zeroize();
    }
}

pub(super) struct Candidates {
    pub(super) app_id: String,
    pub(super) secrets: Vec<String>,
}

impl Drop for Candidates {
    fn drop(&mut self) {
        self.secrets.zeroize();
    }
}

impl QobuzClient {
    #[cfg(all(test, not(target_os = "macos")))]
    pub async fn validate_account(
        &self,
        input: &Credentials,
    ) -> Result<(Credentials, String), QobuzError> {
        let (credentials, id, _) = self.validate_account_with_phase(input, false, |_| {}).await?;
        Ok((credentials, id))
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) async fn validate_account_with_phase(
        &self,
        input: &Credentials,
        retry_reused_pair: bool,
        on_phase: impl FnMut(AuthPhase) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        if input.transport == TokenTransport::HeaderOnly {
            return self.validate_with_candidates_with_phase(input, None, on_phase).await;
        }
        validation_deadline(validate_token(
            input.clone(),
            retry_reused_pair,
            on_phase,
            || self.discover_app_credentials(),
            |credentials| async move { self.account_identity(&credentials).await },
        ))
        .await
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn validate_account(
        &self,
        input: &Credentials,
        retry_reused_pair: bool,
        remembered_pair: Option<&AppPair>,
    ) -> Result<(Credentials, String), QobuzError> {
        let (credentials, id, _) = self
            .validate_account_with_phase(input, retry_reused_pair, remembered_pair, |_| {})
            .await?;
        Ok((credentials, id))
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn validate_account_with_phase(
        &self,
        input: &Credentials,
        retry_reused_pair: bool,
        remembered_pair: Option<&AppPair>,
        on_phase: impl FnMut(AuthPhase) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        if input.transport == TokenTransport::HeaderOnly {
            return self.validate_with_candidates_with_phase(input, None, on_phase).await;
        }
        validation_deadline(validate_token(
            input.clone(),
            retry_reused_pair,
            remembered_pair,
            on_phase,
            || self.discover_app_credentials(),
            |credentials| async move { self.account_identity(&credentials).await },
        ))
        .await
    }

    #[cfg(all(target_os = "macos", test))]
    pub(super) async fn validate_with_candidates(
        &self,
        input: &Credentials,
        discovered: Option<Candidates>,
    ) -> Result<(Credentials, String), QobuzError> {
        let (credentials, id, _) = self
            .validate_with_candidates_with_phase(input, discovered, |_| {})
            .await?;
        Ok((credentials, id))
    }

    pub(super) async fn validate_with_candidates_with_phase(
        &self,
        input: &Credentials,
        discovered: Option<Candidates>,
        on_phase: impl FnMut(AuthPhase) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        validation_deadline(self.validate_hosted(input, discovered, on_phase)).await
    }

    async fn account_identity(
        &self,
        credentials: &Credentials,
    ) -> Result<(String, SessionSummary), QobuzError> {
        let body = self
            .request_with_budget("user/get", Vec::new, credentials, &RetryBudget::validation())
            .await
            .map_err(|failure| validation_error(failure.error))?;
        let id = verified_account_id(&body)?;
        let summary = parse_session_summary(&body, credentials.transport, credentials.access_mode);
        Ok((id, summary))
    }

    async fn validate_hosted(
        &self,
        input: &Credentials,
        discovered: Option<Candidates>,
        mut on_phase: impl FnMut(AuthPhase) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        let mut effective = normalized_credentials(input.clone())?;
        if effective.transport != TokenTransport::HeaderOnly {
            return Err(app_pair_rejected());
        }
        let candidates = if let Some(candidates) = discovered {
            candidates
        } else if valid_app_id(&effective.app_id) && !effective.app_secret.is_empty() {
            Candidates {
                app_id: effective.app_id.clone(),
                secrets: vec![std::mem::take(&mut effective.app_secret)],
            }
        } else {
            return Err(app_pair_rejected());
        };
        zeroize_replace(&mut effective.app_id, &candidates.app_id);
        on_phase(AuthPhase::VerifyingIdentity);
        let (account_id, mut summary) = self.account_identity(&effective).await?;
        on_phase(AuthPhase::ProbingStream);
        let budget = RetryBudget::validation();
        let mut probes = SigningProbes::new();
        let mut inconclusive = false;
        let mut preview_secret = None;
        for secret in &candidates.secrets {
            if probes.remaining == 0 {
                break;
            }
            zeroize_replace(&mut effective.app_secret, secret);
            let credentials = &effective;
            let budget = &budget;
            let outcome = probe_candidate(
                &mut probes,
                |track_id: String, format_id| async move {
                    let offer = self
                        .signed_stream_request_with_budget(&track_id, format_id, credentials, budget)
                        .await;
                    verify_discovered_offer(offer, format_id)
                },
                || self.alternate_signing_tracks(credentials, budget),
            )
            .await?;
            match outcome {
                SigningProbe::Verified => {
                    effective.access_mode = AccessMode::Full;
                    if summary.tier_label.is_none() {
                        summary.tier_label = Some("Studio".to_owned());
                    }
                    return Ok((effective, account_id, summary));
                }
                SigningProbe::Preview => {
                    preview_secret.get_or_insert(secret);
                }
                SigningProbe::Unavailable => inconclusive = true,
                SigningProbe::Rejected => (),
            }
        }
        if let Some(secret) = preview_secret {
            zeroize_replace(&mut effective.app_secret, secret);
            effective.access_mode = AccessMode::Preview;
            summary.tier_label = Some("MP3 previews".to_owned());
            return Ok((effective, account_id, summary));
        }
        if inconclusive {
            Err(signing_inconclusive())
        } else {
            Err(app_pair_rejected())
        }
    }

    async fn alternate_signing_tracks(
        &self,
        credentials: &Credentials,
        budget: &RetryBudget,
    ) -> Result<Vec<String>, QobuzError> {
        match self
            .request_with_budget(
                "track/search",
                || vec![("query", "love".into()), ("limit", "20".into())],
                credentials,
                budget,
            )
            .await
        {
            Ok(body) => Ok(alternate_track_ids(&body)),
            Err(failure) if validation_interrupted(failure.error.code) => {
                Err(validation_error(failure.error))
            }
            Err(_) => Ok(Vec::new()),
        }
    }
}

async fn validation_deadline<T>(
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

fn normalized_credentials(mut credentials: Credentials) -> Result<Credentials, QobuzError> {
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

async fn validate_token<Discover, Verify>(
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
    // Repeating an App ID with another secret cannot change identity verification.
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
            return Err(QobuzError::new("invalid_app_id", "Enter a nine-digit Qobuz App ID.", false));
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
    // The first provider-bundle candidate is provisional signing material.
    // Identity validation has no signed operations and does not prove this value.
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

fn app_pair_rejected() -> QobuzError {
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

pub(super) fn validation_error(error: QobuzError) -> QobuzError {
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

fn verified_account_id(account: &Value) -> Result<String, QobuzError> {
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
    let user = account.get("user").filter(|v| v.is_object()).unwrap_or(account);
    let auth_method = Some(match transport {
        TokenTransport::HeaderOnly => "email",
        TokenTransport::Query => "token",
    });
    let masked_hint = ["email", "login", "display_name"]
        .iter()
        .filter_map(|field| user.get(*field).and_then(Value::as_str))
        .find_map(mask_identity_hint);
    let tier_label = parse_tier_label(user, access_mode);
    SessionSummary { tier_label, masked_hint, auth_method }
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
    let hires = user.pointer("/credential/parameters/hires_streaming").and_then(Value::as_bool);
    let lossless = user.pointer("/credential/parameters/lossless_streaming").and_then(Value::as_bool);
    if hires == Some(true) || lossless == Some(true) {
        return Some("Studio".to_owned());
    }
    if (hires == Some(false) && lossless == Some(false))
        || labels.iter().any(|text| text.contains("mp3") || text.contains("preview") || text.contains("free"))
    {
        return Some("MP3 previews".to_owned());
    }
    (access_mode == AccessMode::Full).then(|| "Studio".to_owned())
}


