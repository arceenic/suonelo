use super::super::QobuzError;
use super::AuthPhase;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use std::sync::{Arc, Mutex};
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, ipc::Channel,
    webview::NewWindowResponse,
};
use tokio::sync::oneshot;
use url::Url;
use zeroize::Zeroizing;

const HOSTED_SIGN_IN: &str = "https://www.qobuz.com/signin/oauth";
const SIGN_IN_WINDOW_PREFIX: &str = "qobuz-sign-in-";

pub(crate) fn focus_sign_in_window(app: &AppHandle, label: &str) -> Result<(), QobuzError> {
    if !label.starts_with(SIGN_IN_WINDOW_PREFIX) {
        return Err(window_closed());
    }
    let Some(window) = app.get_webview_window(label) else {
        return Err(window_closed());
    };
    let _ = window.unminimize();
    window.set_focus().map_err(|_| cannot_open())
}

pub(super) struct HostedAttempt {
    pub state: Zeroizing<String>,
    pub verifier: Zeroizing<String>,
    pub callback: Url,
    pub authorization: Url,
}

impl HostedAttempt {
    pub(super) fn new(app_id: &str) -> Result<Self, QobuzError> {
        let state = random_nonce::<32>()?;
        let verifier = random_nonce::<48>()?;
        let challenge = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
        // The owned webview consumes this navigation before a request can reach loopback.
        let callback = Url::parse(&format!("http://localhost:43871/suonelo/qobuz/{}", *state))
            .expect("fixed loopback origin and URL-safe state");
        let mut authorization = Url::parse(HOSTED_SIGN_IN).expect("fixed Qobuz sign-in URL");
        authorization
            .query_pairs_mut()
            .append_pair("ext_app_id", app_id)
            .append_pair("redirect_url", callback.as_str())
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(Self {
            state,
            verifier,
            callback,
            authorization,
        })
    }

    pub(super) async fn code(
        &self,
        parent: WebviewWindow,
        phase: &Channel<AuthPhase>,
        on_window: impl FnOnce(&str),
    ) -> Result<BrowserWait, QobuzError> {
        let label = format!("{SIGN_IN_WINDOW_PREFIX}{}", *self.state);
        let (send, receive) = oneshot::channel();
        let window = self.build_sign_in_window(&parent, &label, send)?;
        let browser = BrowserWait { window, receive };
        #[cfg(target_os = "macos")]
        {
            // Install the frame policy before the provider document can load.
            crate::platform::macos_webview::install(&browser.window, self.callback.clone())
                .await
                .map_err(|_| cannot_open())?;
            browser
                .window
                .navigate(self.authorization.clone())
                .map_err(|_| cannot_open())?;
        }
        on_window(&label);
        phase
            .send(AuthPhase::WaitingForBrowser)
            .map_err(|_| window_closed())?;
        Ok(browser)
    }

    fn build_sign_in_window(
        &self,
        parent: &WebviewWindow,
        label: &str,
        send: oneshot::Sender<Result<Zeroizing<String>, QobuzError>>,
    ) -> Result<WebviewWindow, QobuzError> {
        let callback = self.callback.clone();
        let state = self.state.clone();
        let send = Arc::new(Mutex::new(Some(send)));
        let navigation = send.clone();
        #[cfg(target_os = "macos")]
        let initial_url = Url::parse("about:blank").expect("fixed blank URL");
        #[cfg(not(target_os = "macos"))]
        let initial_url = self.authorization.clone();
        let window = WebviewWindowBuilder::new(
            parent.app_handle(),
            label.to_owned(),
            WebviewUrl::External(initial_url),
        )
        .parent(parent)
        .map_err(|_| cannot_open())?
        .title("Sign in to Qobuz")
        .inner_size(580.0, 720.0)
        .min_inner_size(360.0, 480.0)
        .center()
        .incognito(true)
        .devtools(false)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .on_navigation(move |url| {
            if is_callback(url, &callback) {
                if let Some(sender) = navigation.lock().expect("sign-in callback mutex").take() {
                    let _ = sender.send(callback_code(url, &state));
                }
                return false;
            }
            provider_page(url)
        })
        .build()
        .map_err(|_| cannot_open())?;
        window.on_window_event(move |event| {
            if matches!(event, WindowEvent::Destroyed)
                && let Some(sender) = send.lock().expect("sign-in callback mutex").take()
            {
                let _ = sender.send(Err(window_closed()));
            }
        });
        Ok(window)
    }
}

use sha2::Digest;

pub(super) struct BrowserWait {
    window: WebviewWindow,
    pub receive: oneshot::Receiver<Result<Zeroizing<String>, QobuzError>>,
}

impl Drop for BrowserWait {
    fn drop(&mut self) {
        let _ = self.window.destroy();
    }
}

fn random_nonce<const N: usize>() -> Result<Zeroizing<String>, QobuzError> {
    let mut bytes = Zeroizing::new([0_u8; N]);
    OsRng
        .try_fill_bytes(&mut bytes[..])
        .map_err(|_| cannot_open())?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(&bytes[..])))
}

pub(crate) fn provider_page(url: &Url) -> bool {
    crate::net_url::is_https_url(url)
        && matches!(url.host_str(), Some("www.qobuz.com" | "qobuz.com"))
        && url.port().is_none()
}

pub(crate) fn is_callback(url: &Url, callback: &Url) -> bool {
    url.origin() == callback.origin()
        && url.path() == callback.path()
        && url.username().is_empty()
        && url.password().is_none()
}

pub(super) fn callback_code(url: &Url, state: &str) -> Result<Zeroizing<String>, QobuzError> {
    if url.fragment().is_some() || url.query().is_none_or(|query| query.len() > 8192) {
        return Err(invalid_callback());
    }
    let mut code = None;
    let mut echoed = false;
    for (field, value) in url.query_pairs() {
        match field.as_ref() {
            "code_autorisation"
                if code.is_none()
                    && !value.is_empty()
                    && value.len() <= 4096
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b)) =>
            {
                code = Some(Zeroizing::new(value.into_owned()));
            }
            "state" if !echoed && value == state => echoed = true,
            "error" if value == "access_denied" => return Err(window_closed()),
            _ => return Err(invalid_callback()),
        }
    }
    code.ok_or_else(invalid_callback)
}

fn cannot_open() -> QobuzError {
    QobuzError::new(
        "email_window_unavailable",
        "Suonelo could not open the Qobuz sign-in window.",
        true,
    )
}

pub(super) fn window_closed() -> QobuzError {
    QobuzError::new("email_cancelled", "Qobuz sign-in was cancelled.", true)
}

pub(super) fn invalid_callback() -> QobuzError {
    QobuzError::new(
        "email_callback_invalid",
        "Qobuz returned an unexpected sign-in response. Sign in again to retry.",
        true,
    )
}
