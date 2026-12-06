use super::{
    API, ApiError, Credentials, Params, QobuzClient, QobuzError, TokenTransport, account_key,
    api_response, clean_metadata, network_failure, no_response,
};
use crate::recovery::{ApiOutcome, RetryBudget};
use reqwest::{RequestBuilder, StatusCode, header::HeaderValue};
use serde_json::Value;
impl QobuzClient {
    pub(super) async fn request(
        &self,
        endpoint: &'static str,
        params: impl Fn() -> Params,
        credentials: &Credentials,
    ) -> Result<Value, ApiError> {
        self.request_with_budget(endpoint, params, credentials, &RetryBudget::default())
            .await
    }

    pub(super) fn authenticated_request(
        &self,
        endpoint: &'static str,
        mut params: Params,
        credentials: &Credentials,
    ) -> Result<RequestBuilder, ApiError> {
        let request = self
            .api
            .get(format!("{API}{endpoint}"))
            .header("X-App-Id", &credentials.app_id);
        match credentials.transport {
            TokenTransport::Query => {
                params.push(("user_auth_token", credentials.token.clone()));
                Ok(request.query(&params))
            }
            TokenTransport::HeaderOnly => {
                let mut token = HeaderValue::from_str(&credentials.token).map_err(|_| {
                    QobuzError::new(
                        "invalid_token",
                        "Qobuz returned an unusable session token.",
                        false,
                    )
                })?;
                token.set_sensitive(true);
                Ok(request.query(&params).header("X-User-Auth-Token", token))
            }
        }
    }

    pub(super) async fn request_with_budget(
        &self,
        endpoint: &'static str,
        params: impl Fn() -> Params,
        credentials: &Credentials,
        budget: &RetryBudget,
    ) -> Result<Value, ApiError> {
        #[cfg(all(target_os = "macos", test))]
        if let Some(fixture) = &self.fixture {
            return (fixture.api)(endpoint, params(), credentials);
        }
        let request = self.recovery.request(account_key(credentials));
        loop {
            let permit = request.acquire().await;
            let response = self
                .authenticated_request(endpoint, params(), credentials)?
                .send()
                .await;
            let result = match response {
                Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
                    let retry_after = crate::recovery::retry_after_header(response.headers());
                    permit.finish(ApiOutcome::RateLimited(retry_after));
                    if budget.single_attempt {
                        return Err(QobuzError::new(
                            "rate_limit",
                            "Qobuz is limiting requests. Try again after the cooldown.",
                            true,
                        )
                        .into());
                    }
                    continue;
                }
                Ok(response) => api_response(response, credentials, endpoint).await,
                Err(error) => {
                    let failure = network_failure(&error);
                    if budget.defer_no_response
                        && endpoint == "track/getFileUrl"
                        && no_response(&error)
                    {
                        let outcome = if error.is_timeout() {
                            ApiOutcome::TimedOut
                        } else {
                            ApiOutcome::Transient
                        };
                        permit.finish(outcome);
                        return Err(
                            QobuzError::new("stream_no_response", failure.message, true).into()
                        );
                    }
                    Err(failure.into())
                }
            };
            let outcome = match &result {
                Ok(_) => ApiOutcome::Success,
                Err(error) if error.error.code == "rate_limit" => ApiOutcome::RateLimited(None),
                Err(error) if error.error.code == "api_timeout" => ApiOutcome::TimedOut,
                Err(error) if error.error.code == "network" => ApiOutcome::Transient,
                Err(_) => ApiOutcome::Rejected,
            };
            let probing = permit.probing();
            permit.finish(outcome);
            if budget.single_attempt {
                return result;
            }
            match outcome {
                ApiOutcome::RateLimited(_) => continue,
                ApiOutcome::TimedOut | ApiOutcome::Transient => {
                    let reason = if matches!(outcome, ApiOutcome::TimedOut) {
                        "Qobuz API request timed out. Retrying…"
                    } else {
                        "Qobuz API connection was interrupted. Retrying…"
                    };
                    if budget.wait(reason).await {
                        continue;
                    }
                    if probing {
                        request.block_probe();
                        continue;
                    }
                }
                _ => (),
            }
            return result;
        }
    }

    pub(super) async fn metadata(
        &self,
        endpoint: &'static str,
        params: Params,
        credentials: &Credentials,
    ) -> Result<Value, QobuzError> {
        let mut value = self
            .request(endpoint, || params.clone(), credentials)
            .await
            .map_err(|failure| failure.error)?;
        if !value.is_object() {
            return Err(QobuzError::invalid_response(
                "Qobuz did not return a catalog record.",
            ));
        }
        clean_metadata(&mut value);
        Ok(value)
    }
}
