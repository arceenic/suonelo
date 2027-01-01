use std::{sync::Arc, time::Duration};

use tauri::Manager;
use tauri::http::{Request, Response, StatusCode};

use super::{ArtworkVariant, ExploreArtwork};
use crate::app::App;
use crate::explore::artwork_store::{self, StoredSet};

pub(super) fn descriptor(
    session: &str,
    epoch: u64,
    source: &str,
    set: StoredSet,
) -> ExploreArtwork {
    let variants = set
        .variants
        .into_iter()
        .map(|variant| ArtworkVariant {
            width: variant.width,
            height: variant.height,
            encoded_bytes: variant.encoded_bytes,
            url: format!(
                "{}/{session}/{epoch}/{source}/{}/{width}",
                if cfg!(windows) {
                    "http://suonelo-artwork.localhost"
                } else {
                    "suonelo-artwork://localhost"
                },
                set.revision,
                width = variant.width
            ),
        })
        .collect();
    ExploreArtwork {
        revision: set.revision,
        variants,
    }
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Receives only cache identifiers; it can never read a filesystem path or fetch a remote URL.
pub(crate) fn respond(app: &Arc<App>, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let missing = || {
        Response::builder()
            .status(StatusCode::NOT_FOUND)
            .header("Cache-Control", "no-store")
            .body(Vec::new())
            .expect("static response")
    };
    if request.method() != tauri::http::Method::GET || request.uri().query().is_some() {
        return missing();
    }
    let mut parts = request
        .uri()
        .path()
        .split('/')
        .filter(|part| !part.is_empty());
    let (Some(sess), Some(epoch_s), Some(src), Some(rev), Some(width_s), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return missing();
    };
    if !valid_hash(sess) || !valid_hash(src) || !valid_hash(rev) {
        return missing();
    }
    let (Ok(epoch), Ok(width)) = (epoch_s.parse::<u64>(), width_s.parse::<u32>()) else {
        return missing();
    };
    let account = {
        let state = app.state();
        if state.closing
            || state.account.is_none()
            || state.account_epoch != epoch
            || state.explore.artwork_session() != sess
        {
            return missing();
        }
        let Some(account) = state.fingerprint.clone() else {
            return missing();
        };
        account
    };
    let Some(bytes) = artwork_store::read_jpeg(&app.storage, &account, src, rev, width) else {
        return missing();
    };
    // Recheck after waiting for SQLite; account changes invalidate even an already resolved URL.
    let state = app.state();
    if state.closing
        || state.account_epoch != epoch
        || state.explore.artwork_session() != sess
        || state.fingerprint.as_deref() != Some(account.as_str())
    {
        return missing();
    }
    drop(state);
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "image/jpeg")
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Access-Control-Allow-Origin", "*")
        .body(bytes)
        .expect("static response")
}

const SERVE_QUEUE_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn dispatch(
    app: Arc<App>,
    request: Request<Vec<u8>>,
    respond_with: impl FnOnce(Response<Vec<u8>>) + Send + 'static,
) {
    let semaphore = app.explore_artwork.serving.clone();
    if let Ok(permit) = semaphore.clone().try_acquire_owned() {
        let task_app = app.clone();
        app.spawn_blocking_task(move || {
            let _permit = permit;
            respond_with(respond(&task_app, request));
        });
        return;
    }
    let queue_app = app.clone();
    app.spawn_task(async move {
        let permit = tokio::select! {
            biased;
            _ = queue_app.stop.cancelled() => None,
            acquired = tokio::time::timeout(SERVE_QUEUE_TIMEOUT, semaphore.acquire_owned()) => {
                acquired.ok().and_then(Result::ok)
            }
        };
        let Some(permit) = permit else {
            respond_with(
                Response::builder()
                    .status(StatusCode::TOO_MANY_REQUESTS)
                    .body(Vec::new())
                    .expect("static response"),
            );
            return;
        };
        let task_app = queue_app.clone();
        queue_app.spawn_blocking_task(move || {
            let _permit = permit;
            respond_with(respond(&task_app, request));
        });
    });
}

pub(crate) fn register(builder: tauri::Builder<tauri::Wry>) -> tauri::Builder<tauri::Wry> {
    builder.register_asynchronous_uri_scheme_protocol(
        "suonelo-artwork",
        |context, request, responder| {
            let handle = context.app_handle().clone();
            let Some(app) = handle.try_state::<Arc<App>>() else {
                responder.respond(
                    Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Vec::new())
                        .expect("static response"),
                );
                return;
            };
            dispatch(app.inner().clone(), request, move |response| {
                responder.respond(response);
            });
        },
    )
}
