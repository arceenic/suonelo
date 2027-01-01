mod api;
mod api_log;
pub(crate) mod auth;
pub mod explore;
pub(crate) mod hosted;
mod lyrics;
mod resources;
mod response;
pub mod search;
mod serde_helpers;
mod stream;
mod text;

pub(in crate::qobuz) use response::{bounded_body, network_failure};
pub(crate) use text::is_stripped_metadata_key;
pub(in crate::qobuz) use text::safe_reason;

#[cfg(target_os = "macos")]
pub(crate) use auth::AppPair;
pub use auth::{AccessMode, Credentials, SessionSummary};
pub(crate) use auth::{valid_app_id, valid_token};
pub use lyrics::{Lyrics, LyricsLine, LyricsSource, parse_lrc};
pub use resources::{
    BookmarkSummary, CanonicalResource, ResolvedResource, ResolvedTrack, ResourceKey, ResourceKind,
    album_version, format_album_title, normalize_link,
};
pub use stream::StreamOffer;

use crate::recovery::{Recovery, RecoveryDto};
use md5::{Digest, Md5};
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_helpers::{f64_value, media_url, nonempty, parse_positive_id, u32_value};
#[cfg(all(target_os = "macos", test))]
use serde_json::Value;
use std::{
    fmt,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use text::clean_metadata;

const API: &str = "https://www.qobuz.com/api.json/0.2/";
const PLAYER: &str = "https://play.qobuz.com";
const PLAYER_REFERER: &str = "https://play.qobuz.com/";
const PLAYER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const JSON_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
pub struct QobuzError {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
}

impl QobuzError {
    fn new(code: &'static str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code,
            message: message.into(),
            retryable,
        }
    }

    fn network() -> Self {
        Self::new(
            "network",
            "Could not connect to Qobuz. Check your connection and try again.",
            true,
        )
    }

    fn invalid_response(message: &str) -> Self {
        Self::new("invalid_response", message, true)
    }
}

impl fmt::Display for QobuzError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QobuzError {}

#[derive(Default)]
struct LazyClients {
    api: OnceLock<std::result::Result<Client, ()>>,
    public: OnceLock<std::result::Result<Client, ()>>,
}

#[derive(Clone)]
pub struct QobuzClient {
    clients: Arc<LazyClients>,
    recovery: Arc<Recovery>,
    pub(super) debug_log: Arc<crate::debug_log::DebugLog>,
    #[cfg(target_os = "macos")]
    media_signer: Arc<tokio::sync::Mutex<Option<stream::MediaSigner>>>,
    #[cfg(all(target_os = "macos", test))]
    pub(crate) fixture: Option<Arc<ProviderFixture>>,
    #[cfg(test)]
    bench_api_base: Option<String>,
    #[cfg(test)]
    bypass_recovery: bool,
}

#[cfg(all(target_os = "macos", test))]
type FixtureApi =
    dyn Fn(&'static str, Params, &Credentials) -> Result<Value, ApiError> + Send + Sync;

#[cfg(all(target_os = "macos", test))]
pub(crate) struct ProviderFixture {
    pub(crate) api: Box<FixtureApi>,
    pub(crate) player_text:
        Box<dyn Fn(&str) -> Result<zeroize::Zeroizing<String>, QobuzError> + Send + Sync>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenTransport {
    #[default]
    Query,
    HeaderOnly,
}

impl TokenTransport {
    pub(super) fn is_query(&self) -> bool {
        *self == Self::Query
    }
}

type Params = Vec<(&'static str, String)>;

#[derive(Clone)]
pub(crate) struct ApiError {
    error: QobuzError,
    status: Option<StatusCode>,
}

impl From<QobuzError> for ApiError {
    fn from(error: QobuzError) -> Self {
        Self {
            error,
            status: None,
        }
    }
}

fn build_api_client() -> Result<Client, QobuzError> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in [
        ("Accept", "application/json, text/plain, */*"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Origin", PLAYER),
        ("Referer", PLAYER_REFERER),
        (
            "Sec-Ch-Ua",
            "\"Chromium\";v=\"124\", \"Google Chrome\";v=\"124\", \"Not-A.Brand\";v=\"99\"",
        ),
        ("Sec-Ch-Ua-Mobile", "?0"),
        ("Sec-Ch-Ua-Platform", "\"Windows\""),
        ("Sec-Fetch-Dest", "empty"),
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Site", "same-site"),
    ] {
        headers.insert(name, reqwest::header::HeaderValue::from_static(value));
    }
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .user_agent(PLAYER_UA)
        .default_headers(headers)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| QobuzError::network())
}

fn build_public_client() -> Result<Client, QobuzError> {
    Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| QobuzError::network())
}

impl QobuzClient {
    pub fn new() -> Result<Self, QobuzError> {
        Ok(Self {
            clients: Arc::new(LazyClients::default()),
            recovery: Arc::new(Recovery::default()),
            debug_log: crate::debug_log::DebugLog::inert(),
            #[cfg(target_os = "macos")]
            media_signer: Arc::new(tokio::sync::Mutex::new(None)),
            #[cfg(all(target_os = "macos", test))]
            fixture: None,
            #[cfg(test)]
            bench_api_base: None,
            #[cfg(test)]
            bypass_recovery: false,
        })
    }

    pub(crate) fn with_debug_log(mut self, debug_log: Arc<crate::debug_log::DebugLog>) -> Self {
        self.debug_log = debug_log;
        self
    }

    pub(super) fn api_client(&self) -> Result<&Client, QobuzError> {
        self.clients
            .api
            .get_or_init(|| build_api_client().map_err(|_| ()))
            .as_ref()
            .map_err(|_| QobuzError::network())
    }

    pub(super) fn public_client(&self) -> Result<&Client, QobuzError> {
        self.clients
            .public
            .get_or_init(|| build_public_client().map_err(|_| ()))
            .as_ref()
            .map_err(|_| QobuzError::network())
    }

    #[cfg(test)]
    pub(crate) fn for_bench(api_base: String) -> Result<Self, QobuzError> {
        let api = Client::builder()
            .https_only(false)
            .redirect(Policy::none())
            .user_agent(PLAYER_UA)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| QobuzError::network())?;
        Ok(Self {
            clients: Arc::new(LazyClients {
                api: OnceLock::from(Ok(api)),
                public: OnceLock::new(),
            }),
            recovery: Arc::new(Recovery::default()),
            debug_log: crate::debug_log::DebugLog::inert(),
            #[cfg(target_os = "macos")]
            media_signer: Arc::new(tokio::sync::Mutex::new(None)),
            #[cfg(all(target_os = "macos", test))]
            fixture: None,
            bench_api_base: Some(api_base),
            bypass_recovery: true,
        })
    }

    #[cfg(test)]
    pub fn http_client(&self) -> &Client {
        self.public_client().expect("public HTTP client")
    }

    #[cfg(test)]
    pub(crate) fn is_api_client_initialized(&self) -> bool {
        self.clients.api.get().is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_public_client_initialized(&self) -> bool {
        self.clients.public.get().is_some()
    }

    pub fn recovery(&self) -> &Arc<Recovery> {
        &self.recovery
    }

    pub fn recovery_status(&self, account: Option<&Credentials>) -> RecoveryDto {
        self.recovery.status(account.map(account_key))
    }

    pub(crate) fn require_connection_retry(&self, account: &Credentials) {
        self.recovery.require_connection_retry(account_key(account));
    }

    pub(crate) fn account_cooldown_deadline(
        &self,
        account: &Credentials,
    ) -> Option<std::time::Instant> {
        self.recovery.account_deadline(account_key(account))
    }

    pub fn retry_connection(&self) {
        self.recovery.retry_connection();
    }

    pub fn retry_account_connection(&self, account: &Credentials) {
        self.recovery.retry_account_connection(account_key(account));
    }

    pub fn api_waiting_reason(&self, account: &Credentials) -> Option<String> {
        self.recovery.api_waiting_reason(account_key(account))
    }
}

fn account_key(credentials: &Credentials) -> u64 {
    let mut hash = DefaultHasher::new();
    credentials.token.hash(&mut hash);
    hash.finish()
}

pub(super) fn zeroize_replace(dst: &mut String, src: &str) {
    use zeroize::Zeroize;
    dst.zeroize();
    dst.push_str(src);
}

fn signed_params(signature_base: &str, secret: &str) -> Params {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let timestamp = timestamp.to_string();
    let mut digest = Md5::new();
    digest.update(signature_base);
    digest.update(&timestamp);
    digest.update(secret);
    vec![
        ("request_ts", timestamp),
        ("request_sig", format!("{:x}", digest.finalize())),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use response::{api_failure, identity_rejection};
    use serde_json::json;

    #[test]
    fn client_construction_is_lazy_and_shares_pool_across_clones() {
        let client = QobuzClient::new().unwrap();
        assert!(!client.is_api_client_initialized());
        assert!(!client.is_public_client_initialized());

        let cloned = client.clone();
        assert!(!cloned.is_api_client_initialized());
        assert!(!cloned.is_public_client_initialized());

        let _ = client.api_client().unwrap();
        assert!(client.is_api_client_initialized());
        assert!(cloned.is_api_client_initialized());
        assert!(!client.is_public_client_initialized());

        let _ = cloned.http_client();
        assert!(client.is_public_client_initialized());
        assert!(cloned.is_public_client_initialized());
    }

    #[test]
    fn identity_errors_distinguish_explicit_rejection_and_blocking() {
        for (status, message, code) in [
            (
                StatusCode::UNAUTHORIZED,
                "Invalid credentials from params",
                "account_rejected",
            ),
            (StatusCode::BAD_REQUEST, "Invalid app_id", "invalid_app_id"),
            (
                StatusCode::BAD_REQUEST,
                "Invalid app_id or token",
                "account_rejected",
            ),
            (
                StatusCode::UNAUTHORIZED,
                "Invalid user_auth_token",
                "invalid_token",
            ),
            (StatusCode::FORBIDDEN, "Access denied", "provider_blocked"),
            (StatusCode::FORBIDDEN, "Token blocked", "provider_blocked"),
        ] {
            assert_eq!(
                identity_rejection(status, &json!({"message": message}))
                    .unwrap()
                    .code,
                code
            );
        }
        assert!(identity_rejection(StatusCode::TOO_MANY_REQUESTS, &json!({})).is_none());
    }

    #[test]
    fn email_session_token_is_sensitive_and_excluded_from_the_url() {
        let client = QobuzClient::new().unwrap();
        let credentials = Credentials {
            token: "synthetic-session-value".into(),
            app_id: "123456789".into(),
            app_secret: "fixture".into(),
            transport: TokenTransport::HeaderOnly,
            access_mode: AccessMode::Unknown,
            #[cfg(target_os = "macos")]
            app_pair_discovered: false,
        };
        for endpoint in ["user/get", "track/getFileUrl", "album/search"] {
            let request = client
                .authenticated_request(endpoint, vec![("limit", "1".into())], &credentials)
                .ok()
                .unwrap()
                .build()
                .unwrap();
            assert!(!request.url().as_str().contains(&credentials.token));
            assert!(
                !request
                    .url()
                    .query_pairs()
                    .any(|(key, _)| key == "user_auth_token")
            );
            let header = &request.headers()["x-user-auth-token"];
            assert_eq!(header, credentials.token.as_str());
            assert!(header.is_sensitive());
        }
    }

    #[test]
    fn distinguishes_rejections_without_returning_secrets_or_signed_urls() {
        let credentials = Credentials {
            token: "test-account-credentials".to_owned(),
            app_id: "999999999".to_owned(),
            app_secret: "test-app-secret".to_owned(),
            transport: TokenTransport::Query,
            access_mode: AccessMode::Unknown,
            #[cfg(target_os = "macos")]
            app_pair_discovered: false,
        };
        let bad_token = api_failure(
            StatusCode::BAD_REQUEST,
            &json!({
                "message": "The user_auth_token test-account-credentials is invalid."
            }),
            &credentials,
        );
        assert_eq!(bad_token.error.code, "invalid_token");
        assert!(!bad_token.error.message.contains(&credentials.token));
        let unavailable = api_failure(
            StatusCode::NOT_FOUND,
            &json!({
                "message": "Release is not available in your territory."
            }),
            &credentials,
        );
        assert_eq!(unavailable.error.code, "resource_unavailable");
        assert!(unavailable.error.message.contains("territory"));
        let response_with_url = api_failure(
            StatusCode::NOT_FOUND,
            &json!({
                "message": "Could not find https://example.test/stream?signature=private"
            }),
            &credentials,
        );
        assert!(!response_with_url.error.message.contains("example.test"));
    }
}
