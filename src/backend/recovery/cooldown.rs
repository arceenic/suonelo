use super::Recovery;
use std::{
    borrow::Cow,
    time::{Duration, SystemTime},
};
use tokio::time::Instant;

/// Upper bound on parsed numeric `Retry-After` headers (30 days) to guard `Instant::checked_add`.
const MAX_RETRY_AFTER_SECS: u64 = 30 * 86_400;

/// Normalizes a host name for case-insensitive cooldown lookups without allocating when clean.
pub(super) fn normalize_host(host: &str) -> Cow<'_, str> {
    let trimmed = host.trim();
    if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        Cow::Borrowed(trimmed)
    }
}

/// Returns remaining whole seconds (rounded up) while a deadline is strictly in the future.
pub(super) fn seconds_left(until: Instant) -> Option<u64> {
    let left = until.checked_duration_since(Instant::now())?;
    if left.is_zero() {
        return None;
    }
    Some(
        left.as_secs()
            .saturating_add(u64::from(left.subsec_nanos() != 0)),
    )
}

pub(super) fn cooldown_deadline(header: Option<&str>, fallback: &mut u64) -> Instant {
    let now = Instant::now();
    if let Some(delay) = header
        .map(str::trim)
        .and_then(|value| {
            value
                .parse::<u64>()
                .ok()
                .map(|secs| Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)))
                .or_else(|| {
                    let date = httpdate::parse_http_date(value).ok()?;
                    Some(date.duration_since(SystemTime::now()).unwrap_or_default())
                })
        })
        .and_then(|delay| now.checked_add(delay))
    {
        return delay;
    }
    *fallback = if *fallback == 0 {
        30
    } else {
        (*fallback * 2).min(300)
    };
    now + Duration::from_secs(*fallback)
}

impl Recovery {
    pub(crate) fn rate_limited_host(&self, host: &str, retry_after: Option<&str>) {
        let host = normalize_host(host);
        if host.is_empty() {
            return;
        }
        {
            let mut state = self.lock_state();
            let gate = state.hosts.entry(host.into_owned()).or_default();
            let until = cooldown_deadline(retry_after, &mut gate.fallback);
            gate.until = Some(gate.until.map_or(until, |current| current.max(until)));
        }
        self.changed.notify_waiters();
    }

    pub(crate) fn rate_limited_from_headers(
        &self,
        host: &str,
        headers: &reqwest::header::HeaderMap,
    ) {
        self.rate_limited_host(host, super::retry_after_header(headers));
    }

    pub(crate) fn host_is_throttled(&self, host: &str) -> bool {
        let host = normalize_host(host);
        if host.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut state = self.lock_state();
        let Some(gate) = state.hosts.get_mut(host.as_ref()) else {
            return false;
        };
        let Some(until) = gate.until else {
            return false;
        };
        if until > now {
            return true;
        }
        gate.until = None;
        if gate.fallback == 0 {
            state.hosts.remove(host.as_ref());
        }
        false
    }
}
