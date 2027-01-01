mod discovery;
mod hosted_validation;
mod probe;
pub mod token_extract;
mod validation;

pub(super) use discovery::{exchange_key, parse_player_bundle};
#[cfg(test)]
use probe::{PROBE_TRACK, SIGNING_PROBE_LIMIT};
use probe::{
    SigningProbe, SigningProbes, alternate_track_ids, probe_candidate, signing_inconclusive,
    validation_interrupted, verify_discovered_offer,
};
#[cfg(test)]
use serde_json::Value;
#[cfg(test)]
use std::time::Duration;
pub use token_extract::extract_token_input;
use validation::{
    app_pair_rejected, normalized_credentials, validate_token, validation_deadline,
    validation_error, verified_account_id,
};
pub(crate) use validation::{parse_session_summary, valid_app_id, valid_token};

use super::{QobuzClient, QobuzError, TokenTransport, zeroize_replace};
use crate::recovery::RetryBudget;
use serde::{Deserialize, Serialize};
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
        let (credentials, id, _) = self
            .validate_account_with_phase(input, false, |_| {})
            .await?;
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
            return self
                .validate_with_candidates_with_phase(input, None, on_phase)
                .await;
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
            return self
                .validate_with_candidates_with_phase(input, None, on_phase)
                .await;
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

    pub(crate) async fn live_account_identity(
        &self,
        credentials: &Credentials,
    ) -> Result<String, QobuzError> {
        self.account_identity(credentials).await.map(|(id, _)| id)
    }

    pub(super) async fn account_identity(
        &self,
        credentials: &Credentials,
    ) -> Result<(String, SessionSummary), QobuzError> {
        let body = self
            .request_with_budget(
                "user/get",
                Vec::new,
                credentials,
                &RetryBudget::validation(),
            )
            .await
            .map_err(|failure| validation_error(failure.error))?;
        let id = verified_account_id(&body)?;
        let summary = parse_session_summary(&body, credentials.transport, credentials.access_mode);
        log_identity_verified(&self.debug_log, &body, credentials, &summary);
        Ok((id, summary))
    }

    pub(super) async fn alternate_signing_tracks(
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

fn log_identity_verified(
    log: &crate::debug_log::DebugLog,
    body: &serde_json::Value,
    credentials: &Credentials,
    summary: &SessionSummary,
) {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let user = body.get("user").filter(|v| v.is_object()).unwrap_or(body);
    let mut fields = serde_json::Map::new();
    if let Some(email) = user.get("email").and_then(serde_json::Value::as_str) {
        fields.insert(
            "email".to_owned(),
            serde_json::Value::String(email.to_owned()),
        );
    }
    let account_name = user
        .get("display_name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            let first = user
                .get("firstname")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let last = user
                .get("lastname")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let combined = format!("{first} {last}").trim().to_owned();
            (!combined.is_empty()).then_some(combined)
        })
        .or_else(|| {
            user.get("login")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    if let Some(name) = account_name {
        fields.insert("accountName".to_owned(), serde_json::Value::String(name));
    }
    if let Some(tier) = &summary.tier_label {
        fields.insert(
            "tierLabel".to_owned(),
            serde_json::Value::String(tier.clone()),
        );
    }
    fields.insert(
        "accessMode".to_owned(),
        serde_json::Value::String(format!("{:?}", credentials.access_mode).to_ascii_lowercase()),
    );
    if log.allows(DebugLogVerbosity::Verbose) {
        fields.insert("response".to_owned(), body.clone());
    }
    log.record(
        LogStatus::Info,
        LogCategory::Login,
        DebugLogVerbosity::Minimal,
        "Qobuz account identity verified",
        None,
        Some(fields),
    );
}

#[cfg(test)]
mod tests;
