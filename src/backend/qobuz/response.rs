use super::{
    ApiError, Credentials, JSON_LIMIT, QobuzError, serde_helpers::u32_value, text::safe_reason,
};
use reqwest::{Response, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(super) fn network_failure(error: &reqwest::Error) -> QobuzError {
    if error.is_timeout() {
        QobuzError::new("api_timeout", "The Qobuz API request timed out.", true)
    } else {
        QobuzError::network()
    }
}

pub(super) fn no_response(error: &reqwest::Error) -> bool {
    use std::{error::Error, io::ErrorKind};
    if error.is_timeout() || error.is_connect() {
        return true;
    }
    let mut cause = error.source();
    while let Some(error) = cause {
        if error.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            )
        }) {
            return true;
        }
        cause = error.source();
    }
    false
}

fn classify_error_value(
    status: StatusCode,
    body: &Value,
    credentials: &Credentials,
    endpoint: &'static str,
) -> ApiError {
    if endpoint == "user/get"
        && let Some(error) = identity_rejection(status, body)
    {
        return ApiError {
            error,
            status: Some(status),
        };
    }
    api_failure(status, body, credentials)
}

fn error_status_from_value(value: &Value) -> StatusCode {
    value
        .get("code")
        .and_then(u32_value)
        .and_then(|code| u16::try_from(code).ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(StatusCode::BAD_REQUEST)
}

async fn read_ok_bytes(
    response: Response,
    credentials: &Credentials,
    endpoint: &'static str,
) -> Result<Vec<u8>, ApiError> {
    let status = response.status();
    if status.is_server_error() {
        return Err(classify_error_value(
            status,
            &Value::Null,
            credentials,
            endpoint,
        ));
    }
    let bytes = bounded_body(response, JSON_LIMIT).await?;
    if !status.is_success() {
        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        return Err(classify_error_value(status, &body, credentials, endpoint));
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum CaptureMode {
    None,
    Value,
}

pub(super) struct DecodedResponse<T> {
    pub value: T,
    pub status: StatusCode,
    pub raw: Option<Value>,
}

pub(super) async fn api_response(
    response: Response,
    credentials: &Credentials,
    endpoint: &'static str,
    capture: CaptureMode,
) -> Result<DecodedResponse<Value>, ApiError> {
    let status = response.status();
    let bytes = read_ok_bytes(response, credentials, endpoint).await?;
    let value = serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| QobuzError::invalid_response("Qobuz returned an unreadable API response."))?;
    if value.get("status").and_then(Value::as_str) == Some("error") {
        let code_status = error_status_from_value(&value);
        return Err(classify_error_value(
            code_status,
            &value,
            credentials,
            endpoint,
        ));
    }
    let raw = (capture == CaptureMode::Value).then(|| value.clone());
    Ok(DecodedResponse { value, status, raw })
}

#[derive(Deserialize)]
struct StatusProbe<'a> {
    #[serde(borrow)]
    status: Option<&'a str>,
}

pub(super) async fn api_response_typed<T: DeserializeOwned>(
    response: Response,
    credentials: &Credentials,
    endpoint: &'static str,
    capture: CaptureMode,
) -> Result<DecodedResponse<T>, ApiError> {
    let status = response.status();
    let bytes = read_ok_bytes(response, credentials, endpoint).await?;
    if bytes.windows(7).any(|w| w == b"\"error\"")
        && serde_json::from_slice::<StatusProbe<'_>>(&bytes)
            .is_ok_and(|probe| probe.status == Some("error"))
    {
        let value = serde_json::from_slice::<Value>(&bytes).map_err(|_| {
            QobuzError::invalid_response("Qobuz returned an unreadable API response.")
        })?;
        let code_status = error_status_from_value(&value);
        return Err(classify_error_value(
            code_status,
            &value,
            credentials,
            endpoint,
        ));
    }
    let value = serde_json::from_slice::<T>(&bytes).map_err(|_| {
        let message = if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| !v.is_object()) {
            "Qobuz did not return a catalog record."
        } else {
            "Qobuz returned an unreadable API response."
        };
        ApiError::from(QobuzError::invalid_response(message))
    })?;
    let raw = (capture == CaptureMode::Value)
        .then(|| serde_json::from_slice::<Value>(&bytes).ok())
        .flatten();
    Ok(DecodedResponse { value, status, raw })
}

pub(super) async fn bounded_body(
    mut response: Response,
    limit: usize,
) -> Result<Vec<u8>, QobuzError> {
    let cap = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(limit));
    let mut body = Vec::with_capacity(cap);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| network_failure(&error))?
    {
        if chunk.len() > limit - body.len() {
            return Err(QobuzError::invalid_response(
                "The service response was too large.",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn upstream_message(body: &Value) -> Option<&str> {
    body.get("message")
        .and_then(Value::as_str)
        .or_else(|| body.pointer("/error/message").and_then(Value::as_str))
}

pub(super) fn identity_rejection(status: StatusCode, body: &Value) -> Option<QobuzError> {
    if !matches!(
        status,
        StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ) {
        return None;
    }
    let reason = upstream_message(body)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let app_id = ["app id", "app_id", "application id"]
        .iter()
        .any(|part| reason.contains(part));
    let token = reason.contains("token")
        && ["invalid", "expired", "missing", "revoked", "rejected"]
            .iter()
            .any(|part| reason.contains(part));
    let blocked = ["blocked", "suspended", "captcha", "access denied"]
        .iter()
        .any(|part| reason.contains(part));
    let (code, message) = if blocked || (status == StatusCode::FORBIDDEN && !app_id && !token) {
        ("provider_blocked", "Qobuz blocked account verification.")
    } else if token && !app_id {
        ("invalid_token", "Qobuz rejected the account token.")
    } else if app_id && !reason.contains("token") {
        ("invalid_app_id", "Qobuz rejected the App ID.")
    } else {
        (
            "account_rejected",
            "Qobuz did not identify the rejected credential.",
        )
    };
    Some(QobuzError::new(code, message, false))
}

pub(super) fn api_failure(status: StatusCode, body: &Value, credentials: &Credentials) -> ApiError {
    let upstream = upstream_message(body);
    let message = upstream.and_then(|reason| safe_reason(reason, Some(credentials)));
    let reason = upstream.unwrap_or_default().to_ascii_lowercase();
    let (code, default_message, retryable) = classify_api_failure(status, &reason);
    let detail = match (code, message) {
        ("qobuz_request" | "resource_unavailable" | "quality_unavailable", Some(message)) => {
            format!("{default_message} Qobuz reported: {message}")
        }
        ("qobuz_request", None) => format!("{default_message} HTTP {}.", status.as_u16()),
        _ => default_message.to_owned(),
    };
    ApiError {
        error: QobuzError::new(code, detail, retryable),
        status: Some(status),
    }
}

const FAILURE_RULES: &[(&[&str], &str, &str)] = &[
    (
        &[
            "app id",
            "app_id",
            "app secret",
            "request signature",
            "invalid signature",
            "request_sig",
        ],
        "invalid_app_pair",
        "Qobuz rejected the application ID or secret.",
    ),
    (
        &[
            "subscription",
            "entitlement",
            "eligible",
            "not authorized to stream",
        ],
        "missing_entitlement",
        "This account does not have Qobuz streaming access.",
    ),
    (
        &[
            "formatrestricted",
            "format availability",
            "format not available",
            "unavailable format",
            "not available in this format",
            "not available for this format",
            "invalid format",
            "quality not available",
        ],
        "quality_unavailable",
        "Qobuz does not offer the requested audio quality.",
    ),
    (
        &[
            "not found",
            "not available in your",
            "territory",
            "not streamable",
            "unavailable",
            "not available",
            "invalid album_id",
            "invalid track_id",
            "invalid artist_id",
            "invalid label_id",
            "invalid playlist_id",
        ],
        "resource_unavailable",
        "Qobuz could not find or provide this resource for the current account.",
    ),
];

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|part| haystack.contains(part))
}

fn classify_api_failure(status: StatusCode, reason: &str) -> (&'static str, &'static str, bool) {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return (
            "rate_limit",
            "Qobuz is limiting requests. Try again shortly.",
            true,
        );
    }
    if status.is_server_error() {
        return (
            "network",
            "Qobuz could not complete the request. Try again shortly.",
            true,
        );
    }
    if has_any(reason, FAILURE_RULES[0].0) {
        return (FAILURE_RULES[0].1, FAILURE_RULES[0].2, false);
    }
    if status == StatusCode::UNAUTHORIZED
        || (reason.contains("token") && has_any(reason, &["invalid", "expired", "missing"]))
    {
        return ("invalid_token", "Qobuz rejected the account token.", false);
    }
    for &(needles, code, msg) in &FAILURE_RULES[1..3] {
        if has_any(reason, needles) {
            return (code, msg, false);
        }
    }
    if status == StatusCode::NOT_FOUND || has_any(reason, FAILURE_RULES[3].0) {
        return (FAILURE_RULES[3].1, FAILURE_RULES[3].2, false);
    }
    ("qobuz_request", "Qobuz rejected this request.", false)
}
