use super::ReadContext;
use crate::app::App;
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub(crate) struct DownloadLoad {
    stop: CancellationToken,
    thread: JoinHandle<serde_json::Value>,
}
impl DownloadLoad {
    pub fn start() -> Self {
        let stop = CancellationToken::new();
        let worker_stop = stop.clone();
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            tokio::runtime::Runtime::new().unwrap().block_on(async move {
            let directory=tempfile::tempdir().unwrap();let app=App::initialize_root(directory.path().to_path_buf()).unwrap();
            let bytes=Arc::new(AtomicU64::new(0));let attempts=Arc::new(AtomicU64::new(0));
            let tasks=(0..4).map(|index|stream(app.clone(),worker_stop.clone(),bytes.clone(),attempts.clone(),index));
            ready.send(()).unwrap();futures_util::future::join_all(tasks).await;
            let report=json!({"concurrentTransferWorkers":4,"actualResponseBytes":bytes.load(Ordering::Relaxed),
                "transferMeterBytes":app.meter.drain(),"completedAttempts":attempts.load(Ordering::Relaxed),
                "scope":"production Media.consume_response: reqwestResponse.chunk, bounded8MiBStage writes, realRecovery transferpermit + counters; paced in-memory responsebody, no provider network"});
            app.shutdown().await;report
        })
        });
        started.recv().unwrap();
        Self { stop, thread }
    }
    pub fn finish(self) -> serde_json::Value {
        self.stop.cancel();
        self.thread.join().unwrap()
    }
}

async fn stream(
    app: Arc<App>,
    stop: CancellationToken,
    bytes: Arc<AtomicU64>,
    attempts: Arc<AtomicU64>,
    index: u64,
) {
    let stage = app.media.store.stage(&app.root, ".bin").await.unwrap();
    let transfer = app.qobuz.recovery().transfer(index + 1, 0, 4, |_| {});
    let mut attempt = 0;
    while !stop.is_cancelled() {
        let Some(permit) = transfer.acquire("qualification.test", &stop).await else {
            break;
        };
        attempt += 1;
        let response = body(index as u8);
        let previous = AtomicU64::new(0);
        let progress = |value: crate::media::TransferProgress| {
            let prior = previous.swap(value.received, Ordering::Relaxed);
            let delta = value.received.saturating_sub(prior);
            bytes.fetch_add(delta, Ordering::Relaxed);
            app.meter.record(delta);
        };
        let result = app
            .media
            .consume_response(
                response,
                permit,
                "qualification.test",
                &stage,
                8 * 1024 * 1024,
                ReadContext {
                    transfer: &transfer,
                    cancel: &stop,
                    progress: &progress,
                    attempt,
                },
            )
            .await;
        if result.is_ok() {
            attempts.fetch_add(1, Ordering::Relaxed);
        } else if !stop.is_cancelled() {
            panic!("qualification transfer failed: {result:?}");
        }
    }
    app.media.store.discard(stage).await;
}

fn body(value: u8) -> reqwest::Response {
    let chunks = futures_util::stream::unfold(0, move |index| async move {
        if index >= 128 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        Some((Ok::<_, std::io::Error>(vec![value; 64 * 1024]), index + 1))
    });
    reqwest::Response::from(
        tauri::http::Response::builder()
            .status(200)
            .header("content-length", 8 * 1024 * 1024)
            .body(reqwest::Body::wrap_stream(chunks))
            .unwrap(),
    )
}
