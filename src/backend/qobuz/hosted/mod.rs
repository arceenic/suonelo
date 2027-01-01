mod window;

pub use super::auth::{AuthPhase, SessionSummary};
pub(crate) use window::focus_sign_in_window;
#[cfg(any(target_os = "macos", test))]
pub(crate) use window::{is_callback, provider_page};

use super::{
    API, Credentials, PLAYER, QobuzClient, QobuzError, TokenTransport, bounded_body,
    network_failure, parse_positive_id, valid_token,
};
use reqwest::{RequestBuilder, StatusCode, header::HeaderValue};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use tauri::{WebviewWindow, ipc::Channel};
use window::{HostedAttempt, invalid_callback, window_closed};
use zeroize::Zeroizing;

const WAIT_FOR_BROWSER: Duration = Duration::from_secs(300);
const MAX_EXCHANGE_RESPONSE: usize = 128 * 1024;

#[derive(Deserialize)]
struct ExchangeResponse {
    #[serde(alias = "user_auth_token")]
    token: String,
    user_id: Value,
}

impl Drop for ExchangeResponse {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.token);
    }
}

impl QobuzClient {
    pub async fn sign_in_with_email(
        &self,
        parent: WebviewWindow,
        phase: Channel<AuthPhase>,
        mut on_window: impl FnMut(Option<&str>) + Send,
    ) -> Result<(Credentials, String, SessionSummary), QobuzError> {
        phase
            .send(AuthPhase::PreparingOauth)
            .map_err(|_| window_closed())?;
        let bundle = tokio::time::timeout(Duration::from_secs(45), self.player_bundle())
            .await
            .map_err(|_| timed_out())??;
        let candidates =
            super::auth::parse_player_bundle(&bundle).ok_or_else(automatic_setup_failed)?;
        let key = super::auth::exchange_key(&bundle).ok_or_else(automatic_setup_failed)?;
        drop(bundle);

        let attempt = HostedAttempt::new(&candidates.app_id)?;
        let mut browser = attempt
            .code(parent, &phase, |label| on_window(Some(label)))
            .await?;
        let code = tokio::time::timeout(WAIT_FOR_BROWSER, &mut browser.receive)
            .await
            .map_err(|_| timed_out())?
            .map_err(|_| window_closed())??;
        drop(browser);
        on_window(None);
        phase
            .send(AuthPhase::ExchangingCode)
            .map_err(|_| window_closed())?;

        tokio::time::timeout(Duration::from_secs(60), async {
            let (session, issued_id) = self
                .exchange_email_code(&candidates.app_id, &key, &code, &attempt.verifier)
                .await?;
            let (session, verified_id, summary) = self
                .validate_with_candidates_with_phase(&session, Some(candidates), |next| {
                    let _ = phase.send(next);
                })
                .await?;
            if verified_id != issued_id {
                return Err(QobuzError::new(
                    "email_identity_mismatch",
                    "Qobuz returned conflicting account identities. Sign in again.",
                    true,
                ));
            }
            Ok((session, verified_id, summary))
        })
        .await
        .map_err(|_| timed_out())?
    }

    fn email_exchange_request(
        &self,
        app_id: &str,
        key: &str,
        code: &str,
        verifier: &str,
    ) -> Result<RequestBuilder, QobuzError> {
        Ok(self
            .api_client()?
            .post(format!("{API}oauth/callback"))
            .header("X-App-Id", app_id)
            .header("Origin", PLAYER)
            .header("Referer", format!("{PLAYER}/"))
            .header("Accept", "application/json")
            .form(&[
                ("code", code),
                ("private_key", key),
                ("code_verifier", verifier),
            ]))
    }

    async fn exchange_email_code(
        &self,
        app_id: &str,
        key: &str,
        code: &str,
        verifier: &str,
    ) -> Result<(Credentials, String), QobuzError> {
        const API_HOST: &str = "www.qobuz.com";
        let throttled = || {
            QobuzError::new(
                "rate_limit",
                "Qobuz is limiting sign-in requests. Try again after the cooldown.",
                true,
            )
        };
        if self.recovery.host_is_throttled(API_HOST) {
            return Err(throttled());
        }
        let started = std::time::Instant::now();
        let response = match self
            .email_exchange_request(app_id, key, code, verifier)?
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                log_oauth_exchange(
                    &self.debug_log,
                    crate::debug_log::LogStatus::Error,
                    app_id,
                    None,
                    "network",
                    started.elapsed().as_millis() as u64,
                );
                return Err(network_failure(&error));
            }
        };
        let status = response.status();
        let duration_ms = started.elapsed().as_millis() as u64;
        if status == StatusCode::TOO_MANY_REQUESTS {
            log_oauth_exchange(
                &self.debug_log,
                crate::debug_log::LogStatus::Warning,
                app_id,
                None,
                "429",
                duration_ms,
            );
            self.recovery
                .rate_limited_from_headers(API_HOST, response.headers());
            return Err(throttled());
        }
        if !status.is_success() {
            log_oauth_exchange(
                &self.debug_log,
                crate::debug_log::LogStatus::Error,
                app_id,
                None,
                &status.as_u16().to_string(),
                duration_ms,
            );
            return Err(QobuzError::new(
                "email_exchange_rejected",
                "Qobuz could not complete this email sign-in. Open the sign-in window again to retry.",
                true,
            ));
        }
        let bytes = Zeroizing::new(bounded_body(response, MAX_EXCHANGE_RESPONSE).await?);
        let mut exchanged: ExchangeResponse =
            serde_json::from_slice(&bytes).map_err(|_| invalid_callback())?;
        let issued_id = parse_positive_id(&exchanged.user_id).ok_or_else(invalid_callback)?;
        if !valid_token(&exchanged.token) || HeaderValue::from_str(&exchanged.token).is_err() {
            return Err(invalid_callback());
        }
        log_oauth_exchange(
            &self.debug_log,
            crate::debug_log::LogStatus::Info,
            app_id,
            Some(&exchanged.token),
            &status.as_u16().to_string(),
            duration_ms,
        );
        Ok((
            Credentials {
                token: std::mem::take(&mut exchanged.token),
                app_id: app_id.to_owned(),
                app_secret: String::new(),
                transport: TokenTransport::HeaderOnly,
                access_mode: super::AccessMode::Unknown,
                #[cfg(target_os = "macos")]
                app_pair_discovered: false,
            },
            issued_id,
        ))
    }
}

fn timed_out() -> QobuzError {
    QobuzError::new(
        "email_timeout",
        "Qobuz sign-in timed out. Open the sign-in window to try again.",
        true,
    )
}

fn log_oauth_exchange(
    log: &crate::debug_log::DebugLog,
    status: crate::debug_log::LogStatus,
    app_id: &str,
    session_token: Option<&str>,
    status_code: &str,
    duration_ms: u64,
) {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, redact};
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let mut fields = serde_json::Map::new();
    fields.insert(
        "endpoint".to_owned(),
        serde_json::Value::String("oauth/callback".to_owned()),
    );
    fields.insert(
        "statusCode".to_owned(),
        serde_json::Value::String(status_code.to_owned()),
    );
    fields.insert(
        "durationMs".to_owned(),
        serde_json::Value::from(duration_ms),
    );
    fields.insert(
        "appId".to_owned(),
        serde_json::Value::String(redact::mask_preview(app_id)),
    );
    if let Some(token) = session_token {
        fields.insert(
            "token".to_owned(),
            serde_json::Value::String(redact::mask_preview(token)),
        );
    }
    log.record(
        status,
        LogCategory::Login,
        DebugLogVerbosity::Minimal,
        "Qobuz OAuth POST /oauth/callback",
        None,
        Some(fields),
    );
}

fn automatic_setup_failed() -> QobuzError {
    QobuzError::new(
        "credential_discovery",
        "Suonelo could not set up the Qobuz connection automatically. Try again shortly.",
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    use url::Url;
    use window::callback_code;

    #[test]
    fn requires_the_exact_nonce_bound_destination_and_code_only() {
        let attempt = HostedAttempt::new("123456789").unwrap();
        let mut callback = attempt.callback.clone();
        callback
            .query_pairs_mut()
            .append_pair("code_autorisation", "fixture-code")
            .append_pair("state", &attempt.state);
        assert!(is_callback(&callback, &attempt.callback));
        assert_eq!(
            &*callback_code(&callback, &attempt.state).unwrap(),
            "fixture-code"
        );
        let mut different_port = callback.clone();
        different_port.set_port(Some(43872)).unwrap();
        assert!(!is_callback(&different_port, &attempt.callback));
        assert!(provider_page(
            &Url::parse("https://www.qobuz.com/signin").unwrap()
        ));
        assert!(!provider_page(
            &Url::parse("https://www.qobuz.com.example.test/signin").unwrap()
        ));
        assert!(!provider_page(&callback));
        for query in [
            "code_autorisation=x&state=wrong",
            "code_autorisation=x&code_autorisation=y",
            "code_autorisation=x&token=fixture",
            "user_auth_token=fixture",
        ] {
            callback.set_query(Some(query));
            assert!(callback_code(&callback, &attempt.state).is_err());
        }
    }

    #[test]
    fn code_and_exchange_material_are_sent_in_a_form_body() {
        let client = QobuzClient::new().unwrap();
        let request = client
            .email_exchange_request(
                "123456789",
                "exchange-fixture",
                "code-fixture",
                "verifier-fixture",
            )
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert!(request.url().query().is_none());
        assert_eq!(
            request.headers()["content-type"],
            "application/x-www-form-urlencoded"
        );
        assert_eq!(
            request.body().unwrap().as_bytes().unwrap(),
            b"code=code-fixture&private_key=exchange-fixture&code_verifier=verifier-fixture"
        );
        let attempt = HostedAttempt::new("123456789").unwrap();
        let auth = attempt
            .authorization
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(auth["code_challenge_method"], "S256");
        assert_eq!(
            auth["code_challenge"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(attempt.verifier.as_bytes()))
        );
        assert!(!attempt.authorization.as_str().contains(&**attempt.verifier));
    }
}
