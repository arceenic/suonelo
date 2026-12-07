use std::sync::Arc;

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
    let path: Vec<&str> = request
        .uri()
        .path()
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if path.len() != 5 || !valid_hash(path[0]) || !valid_hash(path[2]) || !valid_hash(path[3]) {
        return missing();
    }
    let (Ok(epoch), Ok(width)) = (path[1].parse::<u64>(), path[4].parse::<u32>()) else {
        return missing();
    };
    let account = {
        let state = app.state();
        if state.closing
            || state.account.is_none()
            || state.account_epoch != epoch
            || state.explore.artwork_session() != path[0]
        {
            return missing();
        }
        let Some(account) = state.fingerprint.clone() else {
            return missing();
        };
        account
    };
    let Some(bytes) = artwork_store::read_jpeg(&app.storage, &account, path[2], path[3], width)
    else {
        return missing();
    };
    // Recheck after waiting for SQLite; account changes invalidate even an already resolved URL.
    let state = app.state();
    if state.closing
        || state.account_epoch != epoch
        || state.explore.artwork_session() != path[0]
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

pub(super) fn dispatch(
    app: Arc<App>,
    request: Request<Vec<u8>>,
    respond_with: impl FnOnce(Response<Vec<u8>>) + Send + 'static,
) {
    let Ok(permit) = app.explore_artwork.serving.clone().try_acquire_owned() else {
        respond_with(
            Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .body(Vec::new())
                .expect("static response"),
        );
        return;
    };
    let task_app = app.clone();
    app.spawn_blocking_task(move || {
        let _permit = permit;
        respond_with(respond(&task_app, request));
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
