use crate::{net_url::ARTWORK_SENSITIVE_QUERY_KEYS, qobuz::is_stripped_metadata_key};
use serde_json::{Map, Value};
use url::Url;

const MAX_DEPTH: usize = 32;
const REDACTED: &str = "[REDACTED]";

const SIGNED_QUERY_KEYS: [&str; 17] = [
    "e",
    "h",
    "s",
    "md5",
    "sig",
    "signature",
    "hmac",
    "request_sig",
    "user_auth_token",
    "auth_token",
    "access_token",
    "token",
    "expires",
    "exp",
    "policy",
    "key-pair-id",
    "x-amz-signature",
];

const EXTRA_SENSITIVE_QUERY_KEYS: [&str; 6] = [
    "code",
    "code_verifier",
    "state",
    "password",
    "private_key",
    "privatekey",
];

pub(crate) fn mask_preview(raw: &str) -> String {
    let count = raw.chars().count();
    if count < 10 {
        return "***".to_owned();
    }
    let prefix: String = raw.chars().take(4).collect();
    let suffix: String = raw.chars().skip(count - 4).collect();
    format!("{prefix}\u{2026}{suffix}")
}

pub(crate) fn redact_url_host_only(raw: &str) -> String {
    match Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
    {
        Some(host) if !host.is_empty() => format!("{host}/{REDACTED}"),
        _ => REDACTED.to_owned(),
    }
}

pub(crate) fn sanitize_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return REDACTED.to_owned();
    };
    if is_signed_or_stream_url(&url) {
        return redact_url_host_only(raw);
    }
    let Some(query) = url.query() else {
        return url.into();
    };
    if query.is_empty() {
        url.set_query(None);
        return url.into();
    }
    let has_sensitive = url
        .query_pairs()
        .any(|(key, _)| is_sensitive_query_key(&key));
    if !has_sensitive {
        return url.into();
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| !is_sensitive_query_key(key))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
    url.into()
}

#[cfg(test)]
pub(crate) fn sanitize_json_value(value: &Value) -> Value {
    sanitize_value_at(value, 0)
}

pub(crate) fn sanitize_map(map: Map<String, Value>) -> Map<String, Value> {
    map.into_iter()
        .map(|(key, value)| {
            let clean = sanitize_entry(&key, &value, 0);
            (key, clean)
        })
        .collect()
}

fn sanitize_value_at(value: &Value, depth: usize) -> Value {
    if depth > MAX_DEPTH {
        return Value::String("[max depth reached]".to_owned());
    }
    match value {
        Value::Object(map) => {
            let out = map
                .iter()
                .map(|(key, val)| (key.clone(), sanitize_entry(key, val, depth)))
                .collect();
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| sanitize_value_at(v, depth + 1))
                .collect(),
        ),
        Value::String(text) => sanitize_string(text),
        scalar => scalar.clone(),
    }
}

fn sanitize_entry(key: &str, value: &Value, depth: usize) -> Value {
    if depth > MAX_DEPTH {
        return Value::String("[max depth reached]".to_owned());
    }
    let lower = key.to_ascii_lowercase();
    if is_unmasked_key(&lower) {
        return match value {
            Value::Object(_) | Value::Array(_) => sanitize_value_at(value, depth + 1),
            scalar => scalar.clone(),
        };
    }
    if lower == "credential" {
        return match value {
            Value::Object(_) | Value::Array(_) => sanitize_value_at(value, depth + 1),
            _ => Value::String(REDACTED.to_owned()),
        };
    }
    if is_masked_preview_key(&lower) {
        return sanitize_masked_value(value);
    }
    if is_host_only_url_key(&lower) {
        return match value {
            Value::String(text) if text.contains("://") => {
                Value::String(redact_url_host_only(text))
            }
            _ => sanitize_value_at(value, depth + 1),
        };
    }
    if lower == "code" {
        return if value.is_string() {
            Value::String(REDACTED.to_owned())
        } else {
            value.clone()
        };
    }
    if is_redacted_key(&lower) || is_stripped_metadata_key(key) {
        return Value::String(REDACTED.to_owned());
    }
    sanitize_value_at(value, depth + 1)
}

fn sanitize_masked_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask_preview(text)),
        Value::Number(num) => Value::String(mask_preview(&num.to_string())),
        Value::Null => Value::Null,
        _ => Value::String(REDACTED.to_owned()),
    }
}

fn sanitize_string(text: &str) -> Value {
    let trimmed = text.trim();
    if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        && !trimmed.chars().any(char::is_whitespace)
    {
        return Value::String(sanitize_url(trimmed));
    }
    Value::String(text.to_owned())
}

fn is_signed_or_stream_url(url: &Url) -> bool {
    let host_lower = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if host_lower.starts_with("streaming-")
        || host_lower.contains(".akamaized.net")
        || (host_lower.contains("stream") && url.query().is_some())
    {
        return true;
    }
    url.query_pairs().any(|(key, _)| {
        SIGNED_QUERY_KEYS
            .iter()
            .any(|signed| key.eq_ignore_ascii_case(signed))
    })
}

fn is_sensitive_query_key(key: &str) -> bool {
    ARTWORK_SENSITIVE_QUERY_KEYS
        .iter()
        .chain(EXTRA_SENSITIVE_QUERY_KEYS.iter())
        .any(|sensitive| key.eq_ignore_ascii_case(sensitive))
}

fn is_unmasked_key(lower: &str) -> bool {
    matches!(
        lower,
        "email" | "firstname" | "lastname" | "login" | "display_name" | "subscription"
    )
}

fn is_masked_preview_key(lower: &str) -> bool {
    matches!(
        lower,
        "app_id" | "x-app-id" | "user_auth_token" | "x-user-auth-token" | "token"
    )
}

fn is_host_only_url_key(lower: &str) -> bool {
    matches!(
        lower,
        "lyrics_url" | "stream_url" | "file_url" | "redirect_url"
    )
}

fn is_redacted_key(lower: &str) -> bool {
    matches!(
        lower,
        "app_secret"
            | "private_key"
            | "privatekey"
            | "password"
            | "passwd"
            | "secret"
            | "code_verifier"
            | "state"
            | "request_sig"
            | "request_ts"
            | "signature"
            | "access_token"
            | "auth_token"
            | "cookie"
            | "set-cookie"
            | "authorization"
            | "device_manufacturer_id"
            | "billing"
            | "payment"
            | "card"
            | "iban"
            | "address"
            | "street"
            | "postal_code"
            | "zip"
            | "phone"
    )
}
