use super::{REUSE_WINDOW_MS, stored_token};
use crate::error::{AppError, Result};
#[cfg(target_os = "macos")]
use crate::qobuz::AppPair;
use crate::qobuz::{Credentials, TokenTransport, valid_app_id};
use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialInput {
    pub token: String,
    pub app_id: Option<String>,
    #[serde(alias = "appSecret")]
    pub secret: Option<String>,
    #[serde(default)]
    pub force_discovery: bool,
    #[cfg(target_os = "macos")]
    #[serde(default)]
    pub remember_saved_app_pair: bool,
}

#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct PreparedToken {
    pub credentials: Credentials,
    pub retry_reused_pair: bool,
    pub remembered_fallback: Option<AppPair>,
    pub remember_pair: bool,
}

impl Drop for CredentialInput {
    fn drop(&mut self) {
        self.token.zeroize();
        self.app_id.zeroize();
        self.secret.zeroize();
    }
}

impl CredentialInput {
    pub(super) fn prepare(
        &self,
        saved: Option<&Credentials>,
        committed_at_ms: Option<u64>,
        now_ms: Option<u64>,
    ) -> Result<(Credentials, bool)> {
        let app_id = self.app_id.as_deref().unwrap_or_default().trim();
        let secret = self.secret.as_deref().unwrap_or_default().trim();
        let automatic = self.is_automatic(app_id, secret)?;
        let extracted = extract_entered_token(&self.token)?;
        let entered = extracted.as_deref().map(String::as_str).unwrap_or("");
        if let Some(reused) = self.reuse_header_only_saved(saved, entered, automatic)? {
            return Ok(reused);
        }
        let token = resolve_validated_token(entered, automatic, saved)?;
        let mut input = Credentials::default();
        input.token = token.to_owned();
        if self.force_discovery {
            return Ok((input, false));
        }
        if !automatic {
            apply_manual_pair(&mut input, app_id, secret)?;
            return Ok((input, false));
        }
        let retry = apply_saved_pair(&mut input, saved, token, committed_at_ms, now_ms);
        Ok((input, retry))
    }

    fn is_automatic(&self, app_id: &str, secret: &str) -> Result<bool> {
        let automatic = app_id.is_empty() && secret.is_empty();
        #[cfg(target_os = "macos")]
        let automatic = self.force_discovery || automatic;
        if !self.force_discovery && app_id.is_empty() != secret.is_empty() {
            return Err(AppError::new(
                "incomplete_app_pair",
                "account",
                "Enter both app fields, or clear both for automatic setup.",
                false,
            ));
        }
        Ok(automatic)
    }

    fn reuse_header_only_saved(
        &self,
        saved: Option<&Credentials>,
        entered: &str,
        automatic: bool,
    ) -> Result<Option<(Credentials, bool)>> {
        let Some(saved) = saved.filter(|saved| saved.transport == TokenTransport::HeaderOnly)
        else {
            return Ok(None);
        };
        if !entered.is_empty() && entered != stored_token(saved) {
            return Ok(None);
        }
        if automatic && !self.force_discovery {
            return Ok(Some((saved.clone(), false)));
        }
        Err(AppError::invalid(
            "account",
            "Sign in with email again or enter a different token.",
        ))
    }
}

fn extract_entered_token(raw: &str) -> Result<Option<Zeroizing<String>>> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    let extracted = crate::qobuz::auth::extract_token_input(raw)
        .map_err(|error| AppError::qobuz(error, "account"))?;
    Ok(Some(extracted.token))
}

fn resolve_validated_token<'a>(
    entered: &'a str,
    automatic: bool,
    saved: Option<&'a Credentials>,
) -> Result<&'a str> {
    let token = if entered.is_empty() && automatic {
        saved.map(stored_token).unwrap_or_default()
    } else {
        entered
    };
    if token.is_empty() {
        return Err(AppError::invalid("account", "Enter your Qobuz token."));
    }
    if !crate::qobuz::valid_token(token) {
        return Err(AppError::new(
            "invalid_token",
            "account",
            "Enter a valid Qobuz account token.",
            false,
        ));
    }
    Ok(token)
}

fn apply_manual_pair(input: &mut Credentials, app_id: &str, secret: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    if !valid_app_id(app_id) {
        return Err(AppError::new(
            "invalid_app_id",
            "account",
            "Enter a nine-digit Qobuz App ID.",
            false,
        ));
    }
    input.app_id = app_id.to_owned();
    input.app_secret = secret.to_owned();
    Ok(())
}

fn apply_saved_pair(
    input: &mut Credentials,
    saved: Option<&Credentials>,
    token: &str,
    committed_at_ms: Option<u64>,
    now_ms: Option<u64>,
) -> bool {
    let complete_pair = |saved: &&Credentials| {
        #[cfg(target_os = "macos")]
        {
            saved.has_token_app_pair()
        }
        #[cfg(not(target_os = "macos"))]
        {
            saved.transport == TokenTransport::Query
                && valid_app_id(&saved.app_id)
                && !saved.app_secret.trim().is_empty()
        }
    };
    let Some(saved) = saved.filter(complete_pair) else {
        return false;
    };
    let replacement = stored_token(saved) != token;
    let age = now_ms
        .zip(committed_at_ms.filter(|committed| *committed > 0))
        .and_then(|(now, committed)| now.checked_sub(committed));
    if replacement && !age.is_some_and(|age| age <= REUSE_WINDOW_MS) {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        input.app_id = saved.app_id.trim().to_owned();
        input.app_secret = saved.app_secret.trim().to_owned();
        input.app_pair_discovered = saved.app_pair_discovered;
    }
    #[cfg(not(target_os = "macos"))]
    {
        input.app_id.clone_from(&saved.app_id);
        input.app_secret.clone_from(&saved.app_secret);
    }
    replacement
}
