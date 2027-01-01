use super::Credentials;
use serde_json::Value;
use std::borrow::Cow;
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// Normalize Qobuz API text (`"..."` -> `'…'` and NFC) with a zero-allocation ASCII/NFC fast path.
pub(super) fn normalize_api_str(raw: &str) -> Cow<'_, str> {
    let has_ellipsis = raw.contains("...");
    if !has_ellipsis && (raw.is_ascii() || is_nfc_quick(raw.chars()) == IsNormalized::Yes) {
        return Cow::Borrowed(raw);
    }
    if !has_ellipsis {
        return Cow::Owned(raw.nfc().collect());
    }
    let replaced = replace_ellipsis(raw);
    if replaced.is_ascii() || is_nfc_quick(replaced.chars()) == IsNormalized::Yes {
        Cow::Owned(replaced)
    } else {
        Cow::Owned(replaced.nfc().collect())
    }
}

pub(super) fn normalize_api_text(raw: String) -> String {
    match normalize_api_str(&raw) {
        Cow::Borrowed(_) => raw,
        Cow::Owned(owned) => owned,
    }
}

fn replace_ellipsis(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("...") {
        out.push_str(&rest[..pos]);
        out.push('…');
        rest = &rest[pos + 3..];
    }
    out.push_str(rest);
    out
}

/// Normalize, strip control chars, cap at 512 chars, and trim non-empty catalog text in one pass.
pub(super) fn clean_catalog_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.is_ascii()
        && trimmed.len() <= 512
        && !trimmed.contains("...")
        && !trimmed.bytes().any(|b| b.is_ascii_control())
    {
        return Some(trimmed.to_owned());
    }
    let normalized = normalize_api_str(trimmed);
    let mut cleaned = String::with_capacity(normalized.len().min(512));
    for ch in normalized.chars().filter(|c| !c.is_control()).take(512) {
        cleaned.push(ch);
    }
    let final_trimmed = cleaned.trim();
    if final_trimmed.is_empty() {
        None
    } else if final_trimmed.len() == cleaned.len() {
        Some(cleaned)
    } else {
        Some(final_trimmed.to_owned())
    }
}

/// Single-pass HTML tag stripper, 7-entity decoder, whitespace collapser, and 2000-char cap.
pub(crate) fn strip_html(raw: &str) -> Option<String> {
    let source: Cow<'_, str> = if raw.is_ascii() || is_nfc_quick(raw.chars()) == IsNormalized::Yes {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(raw.nfc().collect())
    };
    let mut out = String::with_capacity(source.len().min(2000));
    let mut out_chars = 0usize;
    let mut pending_space = false;
    let mut skip_end: Option<&'static [u8]> = None;
    let bytes = source.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() && out_chars < 2000 {
        if bytes[i] == b'<' {
            i = handle_html_tag(bytes, i + 1, &mut skip_end, &mut pending_space);
            continue;
        }
        if skip_end.is_some() {
            let step = source[i..].chars().next().map_or(1, char::len_utf8);
            i += step;
            continue;
        }
        if bytes[i] == b'&'
            && let Some((decoded, len)) = decode_html_entity(&source[i..])
        {
            i += len;
            if decoded == ' ' {
                pending_space = true;
            } else {
                push_collapsed_char(decoded, &mut out, &mut out_chars, &mut pending_space);
            }
            continue;
        }
        if bytes[i..].starts_with(b"...") {
            push_collapsed_char('…', &mut out, &mut out_chars, &mut pending_space);
            i += 3;
            continue;
        }
        let Some(ch) = source[i..].chars().next() else {
            break;
        };
        i += ch.len_utf8();
        if ch.is_whitespace() {
            pending_space = true;
        } else if !ch.is_control() {
            push_collapsed_char(ch, &mut out, &mut out_chars, &mut pending_space);
        }
    }
    if out.is_empty() {
        return None;
    }
    if !raw.is_ascii() && is_nfc_quick(out.chars()) != IsNormalized::Yes {
        out = out.nfc().collect();
    }
    Some(out)
}

fn push_collapsed_char(
    ch: char,
    out: &mut String,
    out_chars: &mut usize,
    pending_space: &mut bool,
) {
    if *pending_space && !out.is_empty() {
        if *out_chars >= 2000 {
            return;
        }
        out.push(' ');
        *out_chars += 1;
    }
    *pending_space = false;
    if *out_chars < 2000 {
        out.push(ch);
        *out_chars += 1;
    }
}

fn handle_html_tag(
    bytes: &[u8],
    mut i: usize,
    skip_end: &mut Option<&'static [u8]>,
    pending_space: &mut bool,
) -> usize {
    let mut tag = [0u8; 32];
    let mut tag_len = 0usize;
    let mut name_len: Option<usize> = None;
    let mut closed = false;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if b == b'>' {
            closed = true;
            break;
        }
        if tag_len < 32 {
            let lower = b.to_ascii_lowercase();
            if lower.is_ascii_whitespace() {
                if tag_len > 0 && name_len.is_none() {
                    name_len = Some(tag_len);
                }
            } else if name_len.is_none() {
                tag[tag_len] = lower;
                tag_len += 1;
            }
        }
    }
    if !closed {
        return bytes.len();
    }
    let name = &tag[..name_len.unwrap_or(tag_len)];
    if skip_end.is_some_and(|end| name == end) {
        *skip_end = None;
    } else if skip_end.is_none() {
        match name {
            b"script" => *skip_end = Some(b"/script"),
            b"style" => *skip_end = Some(b"/style"),
            b"br" | b"br/" | b"/p" | b"p" | b"/div" | b"/li" => *pending_space = true,
            _ => {}
        }
    }
    i
}

fn decode_html_entity(rest: &str) -> Option<(char, usize)> {
    for (entity, ch) in [
        ("&nbsp;", ' '),
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
        ("&apos;", '\''),
    ] {
        if rest.starts_with(entity) {
            return Some((ch, entity.len()));
        }
    }
    None
}

pub(super) fn clean_metadata(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| !is_stripped_metadata_key(name));
            for value in fields.values_mut() {
                clean_metadata(value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(clean_metadata),
        Value::String(text) if !text.contains("://") => {
            *text = normalize_api_text(std::mem::take(text));
        }
        _ => {}
    }
}

pub(crate) fn is_stripped_metadata_key(name: &str) -> bool {
    [
        "user_auth_token",
        "auth_token",
        "access_token",
        "token",
        "app_secret",
        "app_id",
        "request_sig",
        "request_ts",
        "credential",
        "lyrics_url",
        "stream_url",
    ]
    .iter()
    .any(|sensitive| name.eq_ignore_ascii_case(sensitive))
}

pub(in crate::qobuz) fn safe_reason(
    value: &str,
    credentials: Option<&Credentials>,
) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    if value.contains("://")
        || value.contains('@')
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("signature")
        || lower.contains("request_sig")
        || credentials.is_some_and(|credentials| {
            [
                &credentials.token,
                &credentials.app_id,
                &credentials.app_secret,
            ]
            .into_iter()
            .any(|secret| !secret.is_empty() && value.contains(secret))
        })
    {
        return None;
    }
    let mut reason = String::with_capacity(value.len().min(240));
    let mut count = 0usize;
    let mut pending_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if pending_space && !reason.is_empty() {
            if count >= 240 {
                break;
            }
            reason.push(' ');
            count += 1;
        }
        pending_space = false;
        if count >= 240 {
            break;
        }
        reason.push(ch);
        count += 1;
    }
    (!reason.is_empty()).then_some(reason)
}
