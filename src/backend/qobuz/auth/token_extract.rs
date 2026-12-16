use super::{QobuzError, valid_app_id, valid_token};
use regex::Regex;
use std::{fmt, sync::LazyLock};
use zeroize::{Zeroize, Zeroizing};

static HEADER_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[\s"';])x-user-auth-token\s*:\s*(?:"([^"\r\n]*)"|'([^'\r\n]*)'|([^\s"';\\]*))"#,
    )
    .expect("valid header token regex")
});
static QUERY_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[?&;\s"'])user_auth_token=([^&#\s"';]*)"#)
        .expect("valid query token regex")
});
static JSON_USER_AUTH_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)["']user_auth_token["']\s*:\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')"#)
        .expect("valid json user_auth_token regex")
});
static JSON_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)["']token["']\s*:\s*(?:"((?:[^"\\]|\\.)*)"|'((?:[^'\\]|\\.)*)')"#)
        .expect("valid json token regex")
});
static HEADER_APP_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:^|[\s"';])x-app-id\s*:\s*(?:"([0-9]{9})"|'([0-9]{9})'|([0-9]{9}))(?:[\s"';]|$)"#,
    )
    .expect("valid header app_id regex")
});
static QUERY_APP_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(?:^|[?&;\s"'])app_id=([0-9]{9})(?:[&#\s"';]|$)"#)
        .expect("valid query app_id regex")
});
static JSON_APP_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)["']app_id["']\s*:\s*(?:"([0-9]{9})"|'([0-9]{9})'|([0-9]{9}))(?:\s*[,}\s]|$)"#,
    )
    .expect("valid json app_id regex")
});

#[derive(Clone, PartialEq, Eq)]
pub struct ExtractedToken {
    pub token: Zeroizing<String>,
    pub app_id: Option<String>,
    pub extracted: bool,
}

impl fmt::Debug for ExtractedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractedToken")
            .field("token", &"[REDACTED]")
            .field("app_id", &self.app_id)
            .field("extracted", &self.extracted)
            .finish()
    }
}

pub fn extract_token_input(raw: &str) -> Result<ExtractedToken, QobuzError> {
    if raw.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return Err(invalid_token_error());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_token_error());
    }
    let (token, extracted) = if let Some(caps) = HEADER_TOKEN_RE.captures(trimmed) {
        let value = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))
            .map(|m| m.as_str())
            .unwrap_or_default();
        (Zeroizing::new(value.to_owned()), true)
    } else if let Some(caps) = QUERY_TOKEN_RE.captures(trimmed) {
        let value = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let decoded = percent_decode_zeroizing(value).ok_or_else(invalid_token_error)?;
        (decoded, true)
    } else if let Some(caps) = JSON_USER_AUTH_TOKEN_RE
        .captures(trimmed)
        .or_else(|| JSON_TOKEN_RE.captures(trimmed))
    {
        let value = caps
            .get(1)
            .or_else(|| caps.get(2))
            .map(|m| m.as_str())
            .unwrap_or_default();
        let unescaped = unescape_json_zeroizing(value).ok_or_else(invalid_token_error)?;
        (unescaped, true)
    } else {
        if trimmed.starts_with('{')
            || trimmed.starts_with('[')
            || trimmed.contains("://")
            || trimmed.contains('"')
            || trimmed.contains('\'')
        {
            return Err(invalid_token_error());
        }
        (Zeroizing::new(trimmed.to_owned()), false)
    };
    if !valid_token(&token) {
        return Err(invalid_token_error());
    }
    let app_id = if extracted {
        extract_app_id(trimmed)
    } else {
        None
    };
    Ok(ExtractedToken {
        token,
        app_id,
        extracted,
    })
}

fn extract_app_id(raw: &str) -> Option<String> {
    for re in [&*HEADER_APP_ID_RE, &*QUERY_APP_ID_RE, &*JSON_APP_ID_RE] {
        if let Some(caps) = re.captures(raw)
            && let Some(matched) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3))
        {
            let value = matched.as_str();
            if valid_app_id(value) {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn percent_decode_zeroizing(raw: &str) -> Option<Zeroizing<String>> {
    let bytes = raw.as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_nibble(*bytes.get(i + 1)?)?;
            let lo = hex_nibble(*bytes.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    match String::from_utf8(std::mem::take(&mut *out)) {
        Ok(text) => Some(Zeroizing::new(text)),
        Err(error) => {
            let mut invalid = error.into_bytes();
            invalid.zeroize();
            None
        }
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn unescape_json_zeroizing(raw: &str) -> Option<Zeroizing<String>> {
    if !raw.contains('\\') {
        return Some(Zeroizing::new(raw.to_owned()));
    }
    let mut out = Zeroizing::new(String::with_capacity(raw.len()));
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let next = chars.next()?;
        match next {
            '"' | '\\' | '/' => out.push(next),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000C}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let mut code: u32 = 0;
                for _ in 0..4 {
                    let digit = chars.next()?;
                    let byte = u8::try_from(digit).ok().and_then(hex_nibble)?;
                    code = (code << 4) | u32::from(byte);
                }
                out.push(char::from_u32(code)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn invalid_token_error() -> QobuzError {
    QobuzError::new("invalid_token", "Enter a valid Qobuz account token.", false)
}
