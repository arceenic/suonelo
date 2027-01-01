use super::{Credentials, QobuzError, TokenTransport};
use crate::debug_log::{DebugLog, DebugLogVerbosity, LogCategory, LogStatus, redact};
use reqwest::StatusCode;
use serde_json::{Map, Value};

pub(super) struct AttemptMeta<'a> {
    pub endpoint: &'static str,
    pub source: Option<&'static str>,
    pub attempt: u32,
    pub duration_ms: u64,
    pub params: &'a [(&'static str, String)],
    pub credentials: &'a Credentials,
}

pub(super) struct HttpAttemptOutcome<'a> {
    pub status: StatusCode,
    pub body: Option<&'a Value>,
    pub retry_after_secs: Option<u64>,
    pub error: Option<&'a QobuzError>,
    pub will_retry: bool,
}

pub(super) fn log_http_attempt(
    log: &DebugLog,
    meta: &AttemptMeta<'_>,
    outcome: HttpAttemptOutcome<'_>,
) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let log_status = if outcome.status == StatusCode::TOO_MANY_REQUESTS || outcome.will_retry {
        LogStatus::Warning
    } else if outcome.error.is_some() || !outcome.status.is_success() {
        LogStatus::Error
    } else {
        LogStatus::Info
    };
    let mut fields = base_fields(meta, Value::from(outcome.status.as_u16()));
    if log.allows(DebugLogVerbosity::Standard) {
        if let Some(secs) = outcome.retry_after_secs {
            fields.insert("retryAfterSecs".to_owned(), Value::from(secs));
        }
        if let Some(err) = outcome.error {
            fields.insert("errorCode".to_owned(), Value::String(err.code.to_owned()));
            fields.insert("reason".to_owned(), Value::String(err.message.clone()));
        }
        if let Some(body) = outcome.body {
            insert_response_summary(&mut fields, body);
        }
    }
    if log.allows(DebugLogVerbosity::Verbose) {
        insert_query_params(&mut fields, meta.params);
        if let Some(body) = outcome.body {
            fields.insert("response".to_owned(), body.clone());
        }
    }
    let summary = outcome.error.map(|e| e.message.clone());
    log.record(
        log_status,
        LogCategory::Api,
        DebugLogVerbosity::Minimal,
        format!("Qobuz API GET /{}", meta.endpoint),
        summary,
        Some(fields),
    );
}

pub(super) fn log_network_attempt(
    log: &DebugLog,
    meta: &AttemptMeta<'_>,
    status_label: &str,
    error: &QobuzError,
    is_warning: bool,
) {
    if !log.allows(DebugLogVerbosity::Minimal) {
        return;
    }
    let log_status = if is_warning {
        LogStatus::Warning
    } else {
        LogStatus::Error
    };
    let mut fields = base_fields(meta, Value::String(status_label.to_owned()));
    if log.allows(DebugLogVerbosity::Standard) {
        fields.insert("errorCode".to_owned(), Value::String(error.code.to_owned()));
        fields.insert("reason".to_owned(), Value::String(error.message.clone()));
    }
    if log.allows(DebugLogVerbosity::Verbose) {
        insert_query_params(&mut fields, meta.params);
    }
    log.record(
        log_status,
        LogCategory::Api,
        DebugLogVerbosity::Minimal,
        format!("Qobuz API GET /{}", meta.endpoint),
        Some(error.message.clone()),
        Some(fields),
    );
}

fn base_fields(meta: &AttemptMeta<'_>, status_code: Value) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("method".to_owned(), Value::String("GET".to_owned()));
    fields.insert(
        "endpoint".to_owned(),
        Value::String(meta.endpoint.to_owned()),
    );
    fields.insert("statusCode".to_owned(), status_code);
    fields.insert("durationMs".to_owned(), Value::from(meta.duration_ms));
    fields.insert(
        "appId".to_owned(),
        Value::String(redact::mask_preview(&meta.credentials.app_id)),
    );
    fields.insert(
        "token".to_owned(),
        Value::String(redact::mask_preview(&meta.credentials.token)),
    );
    let transport = match meta.credentials.transport {
        TokenTransport::HeaderOnly => "header",
        TokenTransport::Query => "query",
    };
    fields.insert(
        "tokenTransport".to_owned(),
        Value::String(transport.to_owned()),
    );
    fields.insert("attempt".to_owned(), Value::from(meta.attempt));
    if let Some(source) = meta.source {
        fields.insert("source".to_owned(), Value::String(source.to_owned()));
    }
    fields
}

fn insert_query_params(fields: &mut Map<String, Value>, params: &[(&'static str, String)]) {
    if params.is_empty() {
        return;
    }
    let mut map = Map::new();
    for &(key, ref val) in params {
        map.insert(key.to_owned(), Value::String(val.clone()));
    }
    fields.insert("queryParams".to_owned(), Value::Object(map));
}

fn insert_response_summary(fields: &mut Map<String, Value>, body: &Value) {
    let Some(obj) = body.as_object() else {
        return;
    };
    let keys: Vec<Value> = obj.keys().map(|k| Value::String(k.clone())).collect();
    fields.insert("topLevelKeys".to_owned(), Value::Array(keys));
    if let Some(count) = detect_item_count(obj) {
        fields.insert("itemCount".to_owned(), Value::from(count));
    }
}

fn detect_item_count(obj: &Map<String, Value>) -> Option<usize> {
    for key in ["items", "tracks", "albums", "artists", "playlists"] {
        match obj.get(key) {
            Some(Value::Array(items)) => return Some(items.len()),
            Some(Value::Object(nested)) => {
                if let Some(Value::Array(items)) = nested.get("items") {
                    return Some(items.len());
                }
            }
            _ => {}
        }
    }
    None
}
