use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use url::{Host, Url};

use super::{Media, assets::image_data_info};

const MAX_IMAGE_BYTES: usize = 512 * 1024;
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 256;
const DEADLINE: Duration = Duration::from_secs(10);
const DEFAULT_429_COOLDOWN: Duration = Duration::from_secs(10);
const MAX_429_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_INLINE_429_RETRY: Duration = Duration::from_secs(2);

struct CachedImage {
    key: [u8; 32],
    image: Option<Arc<str>>,
    expires: Instant,
}

#[derive(Default)]
struct CacheEntries {
    entries: VecDeque<CachedImage>,
    cached_bytes: usize,
}

pub(super) struct ThumbnailCache {
    entries: Mutex<CacheEntries>,
    cooldowns: Mutex<HashMap<String, Instant>>,
    requests: Semaphore,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self {
            entries: Mutex::new(CacheEntries::default()),
            cooldowns: Mutex::new(HashMap::new()),
            requests: Semaphore::new(6),
        }
    }
}

fn entry_bytes(image: &Option<Arc<str>>) -> usize {
    image.as_ref().map_or(0, |value| value.len())
}

impl ThumbnailCache {
    fn get(&self, key: &[u8; 32]) -> Option<Option<Arc<str>>> {
        let mut cache = self.entries.lock().expect("thumbnail cache lock poisoned");
        let now = Instant::now();
        let mut removed_bytes = 0_usize;
        cache.entries.retain(|entry| {
            let keep = entry.expires > now;
            if !keep {
                removed_bytes = removed_bytes.saturating_add(entry_bytes(&entry.image));
            }
            keep
        });
        cache.cached_bytes = cache.cached_bytes.saturating_sub(removed_bytes);
        let index = cache.entries.iter().position(|entry| &entry.key == key)?;
        let entry = cache.entries.remove(index)?;
        let image = entry.image.clone();
        cache.entries.push_back(entry);
        Some(image)
    }

    fn put(&self, key: [u8; 32], image: Option<Arc<str>>) {
        let mut cache = self.entries.lock().expect("thumbnail cache lock poisoned");
        let now = Instant::now();
        let mut removed_bytes = 0_usize;
        cache.entries.retain(|entry| {
            let keep = entry.key != key && entry.expires > now;
            if !keep {
                removed_bytes = removed_bytes.saturating_add(entry_bytes(&entry.image));
            }
            keep
        });
        cache.cached_bytes = cache.cached_bytes.saturating_sub(removed_bytes);
        let expires = now
            + if image.is_some() {
                Duration::from_secs(3_600)
            } else {
                Duration::from_secs(30)
            };
        cache.cached_bytes = cache.cached_bytes.saturating_add(entry_bytes(&image));
        cache.entries.push_back(CachedImage {
            key,
            image,
            expires,
        });
        while cache.entries.len() > MAX_ENTRIES || cache.cached_bytes > MAX_CACHED_BYTES {
            let Some(removed) = cache.entries.pop_front() else {
                break;
            };
            cache.cached_bytes = cache
                .cached_bytes
                .saturating_sub(entry_bytes(&removed.image));
        }
    }

    fn is_cooling_down(&self, host: &str) -> bool {
        let mut cooldowns = self
            .cooldowns
            .lock()
            .expect("thumbnail cooldown lock poisoned");
        let now = Instant::now();
        cooldowns.retain(|_, until| *until > now);
        cooldowns.get(host).is_some_and(|until| *until > now)
    }

    fn set_cooldown(&self, host: &str, delay: Duration) {
        let mut cooldowns = self
            .cooldowns
            .lock()
            .expect("thumbnail cooldown lock poisoned");
        let until = Instant::now() + delay.min(MAX_429_COOLDOWN);
        cooldowns
            .entry(host.to_ascii_lowercase())
            .and_modify(|existing| {
                if until > *existing {
                    *existing = until;
                }
            })
            .or_insert(until);
    }
}

fn is_disallowed_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    let is_reserved = octets[0] == 0 || octets[0] >= 240;
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_documentation()
        || is_cgnat
        || is_benchmark
        || is_reserved
}

fn is_disallowed_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_disallowed_ipv4(v4);
    }
    let seg0 = ip.segments()[0];
    let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_unique_local || is_link_local
}

fn is_ssrf_url(url: &Url) -> bool {
    match url.host() {
        None => true,
        Some(Host::Ipv4(ip)) => is_disallowed_ipv4(ip),
        Some(Host::Ipv6(ip)) => is_disallowed_ipv6(ip),
        Some(Host::Domain(domain)) => {
            let host = domain.trim_end_matches('.').to_ascii_lowercase();
            if let Ok(ip) = host.parse::<IpAddr>() {
                return match ip {
                    IpAddr::V4(v4) => is_disallowed_ipv4(v4),
                    IpAddr::V6(v6) => is_disallowed_ipv6(v6),
                };
            }
            host.is_empty()
                || host == "localhost"
                || host.ends_with(".localhost")
                || host.ends_with(".local")
                || host.ends_with(".internal")
                || host.ends_with(".arpa")
        }
    }
}

fn source_url(source: &str) -> Option<Url> {
    if source.len() > 4_096 {
        return None;
    }
    let mut url = crate::net_url::parse_https_url(source)?;
    crate::net_url::sanitize_artwork_query(&mut url);
    (url.port().is_none_or(|port| port == 443) && !is_ssrf_url(&url)).then_some(url)
}

fn safe_redirect_url(next: &Url) -> bool {
    next.as_str().len() <= 4_096
        && crate::net_url::is_https_url(next)
        && crate::net_url::is_qobuz_host(next)
        && next.port().is_none_or(|port| port == 443)
        && !is_ssrf_url(next)
}

fn parse_retry_after(header: Option<&str>) -> Option<Duration> {
    let raw = header?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_429_COOLDOWN));
    }
    let date = httpdate::parse_http_date(raw).ok()?;
    let delta = date.duration_since(SystemTime::now()).unwrap_or_default();
    Some(delta.min(MAX_429_COOLDOWN))
}

fn data_uri_bounded(bytes: &[u8], max_bytes: usize, max_dim: u32) -> Option<Arc<str>> {
    if bytes.len() > max_bytes {
        return None;
    }
    let image = image_data_info(bytes).ok()?;
    if image
        .dimensions
        .is_none_or(|(width, height)| width.max(height) > max_dim)
    {
        return None;
    }
    let mime = match image.extension {
        "jpg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    let encoded_len = bytes.len().div_ceil(3).checked_mul(4)?;
    let total_len = "data:;base64,"
        .len()
        .checked_add(mime.len())?
        .checked_add(encoded_len)?;
    let mut out = String::with_capacity(total_len);
    out.push_str("data:");
    out.push_str(mime);
    out.push_str(";base64,");
    STANDARD.encode_string(bytes, &mut out);
    Some(Arc::from(out))
}

#[cfg(test)]
fn data_uri(bytes: &[u8]) -> Option<Arc<str>> {
    data_uri_bounded(bytes, MAX_IMAGE_BYTES, 1_200)
}

enum LookupResult {
    Cached(Option<Arc<str>>),
    Fetched(Option<Arc<str>>),
}

impl Media {
    fn thumbnail_key(source: &str, key_prefix: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(key_prefix);
        hasher.update(source.as_bytes());
        hasher.finalize().into()
    }

    /// The webview only receives a bounded image data URI, never its source URL.
    pub async fn thumbnail(&self, source: &str) -> Option<Arc<str>> {
        self.thumbnail_bounded(source, b"", MAX_IMAGE_BYTES, 1_200)
            .await
    }

    async fn thumbnail_bounded(
        &self,
        source: &str,
        key_prefix: &[u8],
        max_bytes: usize,
        max_dim: u32,
    ) -> Option<Arc<str>> {
        let url = source_url(source)?;
        let key = Self::thumbnail_key(source, key_prefix);
        if let Some(image) = self.thumbnails.get(&key) {
            return image;
        }
        let result = tokio::time::timeout(DEADLINE, async {
            let _permit = self.thumbnails.requests.acquire().await.ok()?;
            if let Some(image) = self.thumbnails.get(&key) {
                return Some(LookupResult::Cached(image));
            }
            Some(LookupResult::Fetched(
                self.fetch_thumbnail(url, max_bytes, max_dim).await,
            ))
        })
        .await
        .ok()
        .flatten();
        match result {
            Some(LookupResult::Cached(image)) => image,
            Some(LookupResult::Fetched(image)) => {
                self.thumbnails.put(key, image.clone());
                image
            }
            None => {
                self.thumbnails.put(key, None);
                None
            }
        }
    }

    async fn fetch_thumbnail(&self, url: Url, max_bytes: usize, max_dim: u32) -> Option<Arc<str>> {
        let bytes = self.fetch_image_bytes(url, max_bytes).await?;
        data_uri_bounded(&bytes, max_bytes, max_dim)
    }

    pub(crate) async fn fetch_image_bytes(
        &self,
        mut url: Url,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        let client = self.client().ok()?;
        let mut retried_429 = false;
        for _ in 0..=5 {
            let host = url.host_str()?.to_ascii_lowercase();
            if self.thumbnails.is_cooling_down(&host) {
                return None;
            }
            let response = match client
                .get(url.clone())
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(_) => {
                    log_thumbnail_warn(&self.debug_log, &url, "Thumbnail fetch failed");
                    return None;
                }
            };
            if response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)?
                    .to_str()
                    .ok()?;
                let mut next = response.url().join(location).ok()?;
                if !safe_redirect_url(&next) {
                    return None;
                }
                crate::net_url::sanitize_artwork_query(&mut next);
                url = next;
                continue;
            }
            if response.status() == StatusCode::TOO_MANY_REQUESTS {
                log_thumbnail_warn(&self.debug_log, &url, "Thumbnail host rate-limited (429)");
                let explicit_delay =
                    parse_retry_after(crate::recovery::retry_after_header(response.headers()));
                if !retried_429
                    && let Some(delay) = explicit_delay
                    && delay <= MAX_INLINE_429_RETRY
                {
                    retried_429 = true;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    continue;
                }
                self.thumbnails
                    .set_cooldown(&host, explicit_delay.unwrap_or(DEFAULT_429_COOLDOWN));
                return None;
            }
            if response.status() != StatusCode::OK {
                log_thumbnail_warn(&self.debug_log, &url, "Thumbnail HTTP error");
                return None;
            }
            return read_bounded_image_body(response, max_bytes).await;
        }
        None
    }
}

fn log_thumbnail_warn(log: &crate::debug_log::DebugLog, url: &Url, action: &str) {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus, redact};
    if !log.allows(DebugLogVerbosity::Standard) {
        return;
    }
    let mut fields = serde_json::Map::new();
    fields.insert(
        "url".to_owned(),
        serde_json::Value::String(redact::sanitize_url(url.as_str())),
    );
    log.record(
        LogStatus::Warning,
        LogCategory::Download,
        DebugLogVerbosity::Standard,
        action,
        None,
        Some(fields),
    );
}

async fn read_bounded_image_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let total = response.content_length();
    if let Some(size) = total
        && (size == 0 || usize::try_from(size).map_or(true, |len| len > max_bytes))
    {
        return None;
    }
    let capacity = total
        .and_then(|size| usize::try_from(size).ok())
        .map_or(0, |len| len.min(max_bytes));
    let mut body = Vec::with_capacity(capacity);
    while let Some(chunk) = response.chunk().await.ok()? {
        let next_len = body.len().checked_add(chunk.len())?;
        if next_len > max_bytes {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    if body.is_empty() || total.is_some_and(|expected| body.len() as u64 != expected) {
        return None;
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn thumbnails_are_bounded_data_images_with_fixed_cache_limits() {
        let image = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a5u0AAAAASUVORK5CYII=").unwrap();
        let encoded = data_uri(&image).unwrap();
        assert!(encoded.starts_with("data:image/png;base64,"));
        assert!(data_uri(b"<svg onload='unexpected'>").is_none());
        assert!(data_uri(&vec![0; MAX_IMAGE_BYTES + 1]).is_none());
        assert!(source_url("https://user:secret@example.com/image.jpg").is_none());
        assert!(source_url("file:///image.jpg").is_none());
        assert!(source_url("https://127.0.0.1/cover.jpg").is_none());
        assert!(source_url("https://169.254.169.254/latest/meta-data/").is_none());
        assert!(source_url("https://[::1]/cover.jpg").is_none());
        assert!(source_url("https://localhost/cover.jpg").is_none());
        assert!(source_url("https://static.qobuz.com:8443/cover.jpg").is_none());
        assert_eq!(
            source_url(
                "https://static.qobuz.com/cover.jpg?user_auth_token=secret&size=600&request_sig=abc"
            )
            .unwrap()
            .as_str(),
            "https://static.qobuz.com/cover.jpg?size=600"
        );
        assert!(safe_redirect_url(
            &Url::parse("https://static.qobuz.com/a.jpg").unwrap()
        ));
        assert!(!safe_redirect_url(
            &Url::parse("https://evil.example/a.jpg").unwrap()
        ));
        assert!(!safe_redirect_url(
            &Url::parse("https://127.0.0.1/a.jpg").unwrap()
        ));

        let cache = ThumbnailCache::default();
        for index in 0..MAX_ENTRIES + 10 {
            let key: [u8; 32] = Sha256::digest(index.to_le_bytes()).into();
            cache.put(key, Some(Arc::from("a".repeat(90_000))));
        }
        let guard = cache.entries.lock().unwrap();
        assert!(guard.entries.len() <= MAX_ENTRIES);
        assert!(guard.cached_bytes <= MAX_CACHED_BYTES);
    }

    async fn spawn_http_sequence(responses: Vec<&'static str>) -> Url {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for body in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0_u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(body.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        Url::parse(&format!("http://{addr}/cover.jpg")).unwrap()
    }

    #[tokio::test]
    async fn fetch_image_bytes_rejects_empty_chunked_bad_redirects_and_cools_down_on_429() {
        let dir = tempfile::tempdir().unwrap();
        let media = Media::new(
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            dir.path().join("db.sqlite3"),
            dir.path().to_path_buf(),
        );

        let empty_chunked = spawn_http_sequence(vec![
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
        ])
        .await;
        assert!(
            media
                .fetch_image_bytes(empty_chunked, MAX_IMAGE_BYTES)
                .await
                .is_none()
        );

        let bad_redirect = spawn_http_sequence(vec![
            "HTTP/1.1 302 Found\r\nLocation: https://not-qobuz.example/evil.jpg\r\nContent-Length: 0\r\n\r\n",
        ])
        .await;
        assert!(
            media
                .fetch_image_bytes(bad_redirect, MAX_IMAGE_BYTES)
                .await
                .is_none()
        );

        let short_retry_429 = spawn_http_sequence(vec![
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd",
        ])
        .await;
        assert_eq!(
            media
                .fetch_image_bytes(short_retry_429, MAX_IMAGE_BYTES)
                .await
                .as_deref(),
            Some(b"abcd".as_slice())
        );

        let long_429 = spawn_http_sequence(vec![
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nwxyz",
        ])
        .await;
        assert!(
            media
                .fetch_image_bytes(long_429.clone(), MAX_IMAGE_BYTES)
                .await
                .is_none()
        );
        // Cooldown is active for 127.0.0.1 now so immediate second request is suppressed cleanly.
        assert!(
            media
                .fetch_image_bytes(long_429, MAX_IMAGE_BYTES)
                .await
                .is_none()
        );
    }
}
