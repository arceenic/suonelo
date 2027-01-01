use super::{
    API, ApiError, Credentials, Params, QobuzClient, QobuzError, TokenTransport, account_key,
    api_log::{AttemptMeta, HttpAttemptOutcome, log_http_attempt, log_network_attempt},
    clean_metadata,
    response::{
        CaptureMode, DecodedResponse, api_response, api_response_typed, network_failure,
        no_response,
    },
};
use crate::{
    debug_log::DebugLogVerbosity,
    recovery::{ApiOutcome, RetryBudget},
};
use reqwest::{RequestBuilder, Response, StatusCode, header::HeaderValue};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{borrow::Cow, future::Future, time::Instant};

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

    fn authenticated_request_slice(
        &self,
        endpoint: &'static str,
        params: &[(&'static str, String)],
        credentials: &Credentials,
    ) -> Result<RequestBuilder, ApiError> {
        #[cfg(test)]
        let base = self.bench_api_base.as_deref().unwrap_or(API);
        #[cfg(not(test))]
        let base = API;
        let client = self.api_client()?;
        let request = client
            .get(format!("{base}{endpoint}"))
            .header("X-App-Id", &credentials.app_id)
            .query(params);
        match credentials.transport {
            TokenTransport::Query => Ok(request.query(&[("user_auth_token", &credentials.token)])),
            TokenTransport::HeaderOnly => {
                let mut token = HeaderValue::from_str(&credentials.token).map_err(|_| {
                    QobuzError::new(
                        "invalid_token",
                        "Qobuz returned an unusable session token.",
                        false,
                    )
                })?;
                token.set_sensitive(true);
                Ok(request.header("X-User-Auth-Token", token))
            }
        }
    }

    #[cfg(test)]
    pub(super) fn authenticated_request(
        &self,
        endpoint: &'static str,
        params: Params,
        credentials: &Credentials,
    ) -> Result<RequestBuilder, ApiError> {
        self.authenticated_request_slice(endpoint, &params, credentials)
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
        let capture = self.capture_mode();
        self.execute_with_recovery_tagged(
            endpoint,
            None,
            || Cow::Owned(params()),
            credentials,
            budget,
            |response| api_response(response, credentials, endpoint, capture),
        )
        .await
    }

    fn capture_mode(&self) -> CaptureMode {
        if self.debug_log.allows(DebugLogVerbosity::Standard) {
            CaptureMode::Value
        } else {
            CaptureMode::None
        }
    }

    async fn execute_with_recovery_tagged<'a, T, Fut>(
        &self,
        endpoint: &'static str,
        source: Option<&'static str>,
        params: impl Fn() -> Cow<'a, [(&'static str, String)]>,
        credentials: &Credentials,
        budget: &RetryBudget,
        decode: impl Fn(Response) -> Fut,
    ) -> Result<T, ApiError>
    where
        Fut: Future<Output = Result<DecodedResponse<T>, ApiError>>,
    {
        #[cfg(test)]
        if self.bypass_recovery {
            let p = params();
            let response = self
                .authenticated_request_slice(endpoint, &p, credentials)?
                .send()
                .await
                .map_err(|error| ApiError::from(network_failure(&error)))?;
            return decode(response).await.map(|d| d.value);
        }
        let request = self.recovery.request(account_key(credentials));
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let permit = request.acquire().await;
            let call_params = params();
            let started = Instant::now();
            let response = self
                .authenticated_request_slice(endpoint, &call_params, credentials)?
                .send()
                .await;
            if let Ok(resp) = &response
                && resp.status() == StatusCode::TOO_MANY_REQUESTS
            {
                let retry_after = crate::recovery::retry_after_header(resp.headers());
                let retry_secs = retry_after.and_then(|s| s.parse::<u64>().ok());
                let meta = AttemptMeta {
                    endpoint,
                    source,
                    attempt,
                    duration_ms: started.elapsed().as_millis() as u64,
                    params: &call_params,
                    credentials,
                };
                log_http_attempt(
                    &self.debug_log,
                    &meta,
                    HttpAttemptOutcome {
                        status: StatusCode::TOO_MANY_REQUESTS,
                        body: None,
                        retry_after_secs: retry_secs,
                        error: None,
                        will_retry: !budget.single_attempt,
                    },
                );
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
            let (http_status, is_timeout, result) = match response {
                Ok(resp) => {
                    let status = resp.status();
                    (Some(status), false, decode(resp).await)
                }
                Err(error) => {
                    let failure = network_failure(&error);
                    if budget.defer_no_response
                        && endpoint == "track/getFileUrl"
                        && no_response(&error)
                    {
                        let meta = AttemptMeta {
                            endpoint,
                            source,
                            attempt,
                            duration_ms: started.elapsed().as_millis() as u64,
                            params: &call_params,
                            credentials,
                        };
                        let deferred = QobuzError::new("stream_no_response", failure.message, true);
                        log_network_attempt(
                            &self.debug_log,
                            &meta,
                            "stream_no_response",
                            &deferred,
                            true,
                        );
                        let outcome = if error.is_timeout() {
                            ApiOutcome::TimedOut
                        } else {
                            ApiOutcome::Transient
                        };
                        permit.finish(outcome);
                        return Err(deferred.into());
                    }
                    (None, error.is_timeout(), Err(failure.into()))
                }
            };
            let outcome = classify_result(&result);
            let probing = permit.probing();
            permit.finish(outcome);
            let retry =
                !budget.single_attempt && should_retry(outcome, probing, budget, &request).await;
            let meta = AttemptMeta {
                endpoint,
                source,
                attempt,
                duration_ms: started.elapsed().as_millis() as u64,
                params: &call_params,
                credentials,
            };
            match &result {
                Ok(decoded) => log_http_attempt(
                    &self.debug_log,
                    &meta,
                    HttpAttemptOutcome {
                        status: decoded.status,
                        body: decoded.raw.as_ref(),
                        retry_after_secs: None,
                        error: None,
                        will_retry: false,
                    },
                ),
                Err(api_err) => {
                    if let Some(status) = api_err.status.or(http_status) {
                        log_http_attempt(
                            &self.debug_log,
                            &meta,
                            HttpAttemptOutcome {
                                status,
                                body: None,
                                retry_after_secs: None,
                                error: Some(&api_err.error),
                                will_retry: retry,
                            },
                        );
                    } else {
                        let label = if is_timeout { "timeout" } else { "network" };
                        log_network_attempt(&self.debug_log, &meta, label, &api_err.error, retry);
                    }
                }
            }
            if !retry {
                return result.map(|d| d.value);
            }
        }
    }

    pub(super) async fn metadata(
        &self,
        endpoint: &'static str,
        params: Params,
        credentials: &Credentials,
    ) -> Result<Value, QobuzError> {
        let capture = self.capture_mode();
        let mut value = self
            .execute_with_recovery_tagged(
                endpoint,
                None,
                || Cow::Borrowed(&params),
                credentials,
                &RetryBudget::default(),
                |response| api_response(response, credentials, endpoint, capture),
            )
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

    pub(super) async fn catalog_typed<T: DeserializeOwned>(
        &self,
        endpoint: &'static str,
        params: Params,
        credentials: &Credentials,
    ) -> Result<T, QobuzError> {
        self.catalog_typed_tagged(endpoint, None, params, credentials)
            .await
    }

    pub(super) async fn catalog_typed_tagged<T: DeserializeOwned>(
        &self,
        endpoint: &'static str,
        source: Option<&'static str>,
        params: Params,
        credentials: &Credentials,
    ) -> Result<T, QobuzError> {
        #[cfg(all(target_os = "macos", test))]
        if let Some(fixture) = &self.fixture {
            let value =
                (fixture.api)(endpoint, params, credentials).map_err(|failure| failure.error)?;
            return serde_json::from_value::<T>(value).map_err(|_| {
                QobuzError::invalid_response("Qobuz returned an unreadable API response.")
            });
        }
        let capture = self.capture_mode();
        self.execute_with_recovery_tagged(
            endpoint,
            source,
            || Cow::Borrowed(&params),
            credentials,
            &RetryBudget::default(),
            |response| api_response_typed(response, credentials, endpoint, capture),
        )
        .await
        .map_err(|failure| failure.error)
    }
}

fn classify_result<T>(result: &Result<T, ApiError>) -> ApiOutcome<'_> {
    match result {
        Ok(_) => ApiOutcome::Success,
        Err(error) if error.error.code == "rate_limit" => ApiOutcome::RateLimited(None),
        Err(error) if error.error.code == "api_timeout" => ApiOutcome::TimedOut,
        Err(error) if error.error.code == "network" => ApiOutcome::Transient,
        Err(_) => ApiOutcome::Rejected,
    }
}

async fn should_retry<'a>(
    outcome: ApiOutcome<'a>,
    probing: bool,
    budget: &RetryBudget,
    request: &crate::recovery::ApiRequest,
) -> bool {
    match outcome {
        ApiOutcome::RateLimited(_) => true,
        ApiOutcome::TimedOut | ApiOutcome::Transient => {
            let reason = if matches!(outcome, ApiOutcome::TimedOut) {
                "Qobuz API request timed out. Retrying…"
            } else {
                "Qobuz API connection was interrupted. Retrying…"
            };
            if budget.wait(reason).await {
                return true;
            }
            if probing {
                request.block_probe();
                return true;
            }
            false
        }
        _ => false,
    }
}
