use url::Url;

pub(crate) const ARTWORK_SENSITIVE_QUERY_KEYS: [&str; 10] = [
    "user_auth_token",
    "auth_token",
    "access_token",
    "token",
    "app_secret",
    "app_id",
    "request_sig",
    "request_ts",
    "credential",
    "signature",
];

pub fn is_https_url(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

pub fn parse_https_url(raw: &str) -> Option<Url> {
    Url::parse(raw).ok().filter(is_https_url)
}

pub fn is_qobuz_host(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host == "qobuz.com" || host.ends_with(".qobuz.com"))
}

fn is_sensitive_artwork_query_key(key: &str) -> bool {
    ARTWORK_SENSITIVE_QUERY_KEYS
        .iter()
        .any(|sensitive| key.eq_ignore_ascii_case(sensitive))
}

/// Strip the 10 sensitive Qobuz auth/signature query keys from an artwork URL in place.
pub(crate) fn sanitize_artwork_query(url: &mut Url) {
    let Some(query) = url.query() else {
        return;
    };
    if query.is_empty() {
        url.set_query(None);
        return;
    }
    if !url
        .query_pairs()
        .any(|(key, _)| is_sensitive_artwork_query_key(&key))
    {
        return;
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(key, _)| !is_sensitive_artwork_query_key(key))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
}

/// Parse an HTTPS Qobuz artwork URL and strip all 10 sensitive auth/signature query parameters.
pub(crate) fn parse_sanitized_qobuz_artwork_url(raw: &str) -> Option<Url> {
    let mut url = parse_https_url(raw.trim())?;
    if !is_qobuz_host(&url) {
        return None;
    }
    sanitize_artwork_query(&mut url);
    Some(url)
}

/// Validate an HTTPS Qobuz artwork URL and return its sanitized string representation.
pub(crate) fn sanitize_qobuz_artwork_url(raw: &str) -> Option<String> {
    parse_sanitized_qobuz_artwork_url(raw).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_all_ten_sensitive_query_keys_case_insensitively_and_preserves_safe_params() {
        for key in ARTWORK_SENSITIVE_QUERY_KEYS {
            let mixed = key.to_ascii_uppercase();
            let raw = format!(
                "  https://static.qobuz.com/images/cover.jpg?{key}=secret&size=600&{mixed}=leak  "
            );
            assert_eq!(
                sanitize_qobuz_artwork_url(&raw).as_deref(),
                Some("https://static.qobuz.com/images/cover.jpg?size=600"),
                "failed for key {key}"
            );
            let only_secret = format!("https://static.qobuz.com/images/cover.jpg?{mixed}=leak");
            assert_eq!(
                sanitize_qobuz_artwork_url(&only_secret).as_deref(),
                Some("https://static.qobuz.com/images/cover.jpg"),
                "failed when {key} is sole query param"
            );
        }
        assert_eq!(
            sanitize_qobuz_artwork_url("https://static.qobuz.com/cover.jpg?").as_deref(),
            Some("https://static.qobuz.com/cover.jpg")
        );
        assert_eq!(
            sanitize_qobuz_artwork_url("https://static.qobuz.com/cover.jpg?size=1200#frag")
                .as_deref(),
            Some("https://static.qobuz.com/cover.jpg?size=1200#frag")
        );
    }

    #[test]
    fn rejects_non_https_userinfo_and_non_qobuz_artwork_urls() {
        for invalid in [
            "",
            "http://static.qobuz.com/a.jpg",
            "https://user:pass@static.qobuz.com/a.jpg",
            "https://user@qobuz.com/a.jpg",
            "https://notqobuz.com/a.jpg",
            "https://qobuz.com.evil.test/a.jpg",
            "javascript:alert(1)",
        ] {
            assert!(
                sanitize_qobuz_artwork_url(invalid).is_none(),
                "should reject {invalid}"
            );
        }
    }

    #[test]
    fn sanitize_artwork_query_mutates_generic_https_urls_without_extra_changes() {
        let mut url =
            Url::parse("https://cdn.example.test/art.jpg?Token=abc&width=300&Signature=xyz")
                .unwrap();
        sanitize_artwork_query(&mut url);
        assert_eq!(url.as_str(), "https://cdn.example.test/art.jpg?width=300");
    }
}
