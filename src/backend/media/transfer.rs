use super::output_store::{CheckCancelled, Stage};
use super::{Media, MediaError, TransferPhase, TransferProgress, read_media};
use crate::recovery::{TransferContext, transfer::TransferPermit};
use std::{sync::atomic::Ordering, time::Duration};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use url::Url;
#[derive(Clone, Copy)]
struct ReadContext<'a> {
    transfer: &'a TransferContext,
    cancel: &'a CancellationToken,
    progress: &'a (dyn Fn(TransferProgress) + Send + Sync),
    attempt: u64,
}

impl Media {
    pub(super) async fn stream(
        &self,
        url: &Url,
        stage: &Stage,
        limit: u64,
        transfer: &TransferContext,
        cancel: &CancellationToken,
        progress: &(impl Fn(TransferProgress) + Send + Sync),
    ) -> Result<(), MediaError> {
        let mut restarted = false;
        loop {
            let attempt = self.next_transfer_attempt.fetch_add(1, Ordering::Relaxed);
            let result = self
                .stream_once(
                    url,
                    stage,
                    limit,
                    ReadContext {
                        transfer,
                        cancel,
                        progress,
                        attempt,
                    },
                )
                .await;
            let Err(error) = result else {
                return Ok(());
            };
            if cancel.is_cancelled() {
                return Err(MediaError::cancelled());
            }
            // The current provider paths have no verified range contract.
            // A new attempt invalidates telemetry from the discarded payload.
            progress(TransferProgress {
                attempt: self.next_transfer_attempt.fetch_add(1, Ordering::Relaxed),
                phase: TransferPhase::Connecting,
                received: 0,
                total: None,
            });
            if error.code != "media_paused" {
                if restarted && error.code == "media_access" {
                    return Err(MediaError::new(
                        "media_pause_expired",
                        "The media URL needs refreshing after pause.",
                        true,
                    ));
                }
                return Err(error);
            }
            tokio::fs::OpenOptions::new()
                .truncate(true)
                .write(true)
                .open(stage.path())
                .await
                .map_err(MediaError::disk)?;
            if !transfer.wait_for_media(cancel).await {
                return Err(MediaError::cancelled());
            }
            restarted = true;
        }
    }

    async fn stream_once(
        &self,
        url: &Url,
        stage: &Stage,
        limit: u64,
        context: ReadContext<'_>,
    ) -> Result<(), MediaError> {
        let ReadContext {
            transfer,
            cancel,
            progress,
            attempt,
        } = context;
        if !crate::net_url::is_https_url(url) {
            return Err(MediaError::new(
                "media_url",
                "The media server returned an unsupported asset URL.",
                false,
            ));
        }
        progress(TransferProgress {
            attempt,
            phase: TransferPhase::Connecting,
            received: 0,
            total: None,
        });
        let (response, permit, response_host) =
            match self.open_response(url, stage, transfer, cancel).await {
                Ok(opened) => opened,
                Err(err) => {
                    log_transfer_error(&self.debug_log, url, &err);
                    return Err(err);
                }
            };
        match self
            .consume_response(response, permit, &response_host, stage, limit, context)
            .await
        {
            Ok(()) => Ok(()),
            Err(err) => {
                log_transfer_error(&self.debug_log, url, &err);
                Err(err)
            }
        }
    }

    async fn consume_response(
        &self,
        mut response: reqwest::Response,
        permit: TransferPermit,
        response_host: &str,
        stage: &Stage,
        limit: u64,
        context: ReadContext<'_>,
    ) -> Result<(), MediaError> {
        let total = response.content_length();
        if total.is_some_and(|size| size == 0 || size > limit) {
            return Err(media_response());
        }
        let raw_file = tokio::fs::OpenOptions::new()
            .truncate(true)
            .write(true)
            .open(stage.path())
            .await
            .map_err(MediaError::disk)?;
        let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, raw_file);
        (context.progress)(TransferProgress {
            attempt: context.attempt,
            phase: TransferPhase::Transferring,
            received: 0,
            total,
        });
        let stream_result =
            stream_response_chunks(&mut response, &permit, &mut file, total, limit, context).await;
        let flush_result = file.flush().await.map_err(MediaError::disk);
        let received = stream_result?;
        flush_result?;
        permit.success_host(response_host);
        drop(response);
        drop(permit);
        (context.progress)(TransferProgress {
            attempt: context.attempt,
            phase: TransferPhase::Processing,
            received,
            total,
        });
        Ok(())
    }

    async fn open_response(
        &self,
        url: &Url,
        stage: &Stage,
        transfer: &TransferContext,
        cancel: &CancellationToken,
    ) -> Result<(reqwest::Response, TransferPermit, String), MediaError> {
        let client = self.client()?;
        let mut current_url = url.clone();
        let mut redirects = 0;
        let mut throttled = false;
        let (response, permit, response_host) = loop {
            let host = current_url.host_str().ok_or_else(media_response)?;
            self.wait_for_drive(stage.path(), transfer, cancel)?;
            let permit = transfer
                .acquire(host, cancel)
                .await
                .ok_or_else(MediaError::cancelled)?;
            let response = read_media(cancel, &permit.pause, async {
                tokio::time::timeout(
                    Duration::from_secs(30),
                    client
                        .get(current_url.clone())
                        .header(reqwest::header::ACCEPT_ENCODING, "identity")
                        .send(),
                )
                .await
                .map_err(|_| media_network())?
                .map_err(|_| media_network())
            })
            .await?;
            if response.status().is_redirection() {
                redirects += 1;
                current_url = next_redirect_url(&response, redirects)?;
                continue;
            }
            let response_host = response
                .url()
                .host_str()
                .ok_or_else(media_response)?
                .to_owned();
            if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                permit.rate_limited_from_headers(&response_host, response.headers());
                current_url = response.url().clone();
                throttled = true;
                continue;
            }
            break (response, permit, response_host);
        };
        check_response_status(response.status(), throttled)?;
        Ok((response, permit, response_host))
    }
}

fn log_transfer_error(log: &crate::debug_log::DebugLog, url: &Url, err: &MediaError) {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus, redact};
    if !log.allows(DebugLogVerbosity::Minimal) || err.code == "cancelled" {
        return;
    }
    let status = if matches!(err.code, "media_paused" | "media_pause_expired") {
        LogStatus::Warning
    } else {
        LogStatus::Error
    };
    let mut fields = serde_json::Map::new();
    fields.insert(
        "url".to_owned(),
        serde_json::Value::String(redact::redact_url_host_only(url.as_str())),
    );
    fields.insert(
        "errorCode".to_owned(),
        serde_json::Value::String(err.code.to_owned()),
    );
    log.record(
        status,
        LogCategory::Download,
        DebugLogVerbosity::Minimal,
        "Media CDN transfer error",
        Some(err.message.clone()),
        Some(fields),
    );
}

async fn stream_response_chunks(
    response: &mut reqwest::Response,
    permit: &TransferPermit,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    total: Option<u64>,
    limit: u64,
    context: ReadContext<'_>,
) -> Result<u64, MediaError> {
    let mut received = 0;
    loop {
        let chunk = read_media(context.cancel, &permit.pause, async {
            tokio::time::timeout(Duration::from_secs(30), response.chunk())
                .await
                .map_err(|_| media_network())?
                .map_err(|_| media_network())
        })
        .await?;
        let Some(chunk) = chunk else {
            break;
        };
        received += chunk.len() as u64;
        if !chunk.is_empty() {
            context.transfer.received(chunk.len() as u64);
        }
        if received > limit || total.is_some_and(|size| received > size) {
            return Err(media_response());
        }
        file.write_all(&chunk).await.map_err(MediaError::disk)?;
        (context.progress)(TransferProgress {
            attempt: context.attempt,
            phase: TransferPhase::Transferring,
            received,
            total,
        });
    }
    if received == 0 || total.is_some_and(|size| received != size) {
        return Err(media_response());
    }
    context.cancel.check()?;
    Ok(received)
}

fn next_redirect_url(response: &reqwest::Response, redirects: usize) -> Result<Url, MediaError> {
    if redirects > 10 {
        return Err(media_response());
    }
    let target = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(media_response)?;
    let target = response.url().join(target).map_err(|_| media_response())?;
    if !crate::net_url::is_https_url(&target) {
        return Err(media_response());
    }
    Ok(target)
}

fn check_response_status(status: reqwest::StatusCode, throttled: bool) -> Result<(), MediaError> {
    match status {
        reqwest::StatusCode::OK => Ok(()),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE => Err(MediaError::new(
            "media_unavailable",
            "The requested media was unavailable at the server.",
            true,
        )),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => Err(MediaError::new(
            if throttled {
                "media_expired"
            } else {
                "media_access"
            },
            "The media server rejected access to this asset.",
            true,
        )),
        status if status.is_server_error() => Err(media_network()),
        _ => Err(media_response()),
    }
}

fn media_network() -> MediaError {
    MediaError::new(
        "media_network",
        "The media transfer was interrupted. Check your connection and retry.",
        true,
    )
}
fn media_response() -> MediaError {
    MediaError::new(
        "media_response",
        "The media server returned an incomplete or unexpected response.",
        true,
    )
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;

#[cfg(all(test, feature = "artwork-qualification"))]
pub(crate) mod qualification;
