use super::{ReadContext, TransferProgress};
use crate::{
    app::App,
    lifecycle::{Phase, PowerEvent},
    media::output_store::Receipt,
};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

type Chunks = tokio::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>;

fn response(chunks: Chunks) -> reqwest::Response {
    let stream = futures_util::stream::unfold(chunks, |mut chunks| async {
        chunks.recv().await.map(|chunk| (chunk, chunks))
    });
    reqwest::Response::from(
        tauri::http::Response::builder()
            .status(200)
            .header("content-length", "24")
            .body(reqwest::Body::wrap_stream(stream))
            .unwrap(),
    )
}

async fn completed_output(app: &App) -> (std::path::PathBuf, Receipt) {
    let done = app.root.join("already-finished.bin");
    let completed = app.media.store.stage(&app.root, ".bin").await.unwrap();
    std::fs::write(completed.path(), b"completed data").unwrap();
    let receipt = Receipt {
        kind: "audio",
        identity: "finished".into(),
        variant: "fixture".into(),
    };
    app.media
        .store
        .publish(completed, &done, &receipt, &CancellationToken::new())
        .await
        .unwrap();
    (done, receipt)
}

#[tokio::test]
async fn lifecycle_interrupts_real_response_chunks_and_restarts_only_the_unfinished_file() {
    let directory = tempfile::tempdir().unwrap();
    let app = App::initialize_root(directory.path().to_owned()).unwrap();
    app.lifecycle.start(app.clone());
    let (done, receipt) = completed_output(&app).await;
    let stage = app.media.store.stage(&app.root, ".bin").await.unwrap();
    let (_, cancel) = app
        .lifecycle
        .bind(&app.stop, &app.stop, &app.tasks)
        .unwrap();
    let retire = cancel.clone().drop_guard();
    let transfer = app.qobuz.recovery().transfer(1, 0, 1, |_| {});
    let permit = transfer.acquire("fixture.test", &cancel).await.unwrap();
    let (send, chunks) = tokio::sync::mpsc::channel(2);
    let (progress, mut progressed) = tokio::sync::mpsc::unbounded_channel();
    let observer = |value: TransferProgress| {
        if value.received > 0 {
            let _ = progress.send(value.received);
        }
    };
    send.send(Ok(vec![1; 16])).await.unwrap();
    let interrupted = {
        let read = app.media.consume_response(
            response(chunks),
            permit,
            "fixture.test",
            &stage,
            100,
            ReadContext {
                transfer: &transfer,
                cancel: &cancel,
                progress: &observer,
                attempt: 1,
            },
        );
        tokio::pin!(read);
        tokio::select! { amount = progressed.recv() => assert_eq!(amount, Some(16)), result = &mut read => panic!("transfer ended before interruption: {result:?}") }
        app.lifecycle.notify(PowerEvent::Suspend);
        read.await
    };
    assert_eq!(interrupted.unwrap_err().code, "cancelled");
    assert_eq!(tokio::fs::read(stage.path()).await.unwrap(), vec![1; 16]);
    assert!(
        app.media
            .store
            .verify(&done, &receipt, &CancellationToken::new())
            .await
            .unwrap()
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.lifecycle.snapshot().phase != Phase::Suspended {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.lifecycle.notify(PowerEvent::Resume);
    let admission = app.lifecycle.wait_awake(&app.stop).await.unwrap();
    assert_eq!(admission.cycle, 1);
    assert!(cancel.is_cancelled());
    drop(retire);
    let (_, fresh) = app
        .lifecycle
        .bind(&app.stop, &app.stop, &app.tasks)
        .unwrap();
    let _retire = fresh.clone().drop_guard();
    let permit = transfer.acquire("fixture.test", &fresh).await.unwrap();
    let (send_full, chunks) = tokio::sync::mpsc::channel(1);
    send_full.send(Ok(vec![2; 24])).await.unwrap();
    drop(send_full);
    app.media
        .consume_response(
            response(chunks),
            permit,
            "fixture.test",
            &stage,
            100,
            ReadContext {
                transfer: &transfer,
                cancel: &fresh,
                progress: &|_| {},
                attempt: 2,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        tokio::fs::read(stage.path()).await.unwrap(),
        vec![2; 24],
        "a fresh attempt truncates the interrupted bytes"
    );
    verify_restarted_output(&app, stage, &fresh, &done, &receipt).await;
    app.shutdown().await;
}

async fn verify_restarted_output(
    app: &App,
    stage: crate::media::output_store::Stage,
    cancel: &CancellationToken,
    done: &std::path::Path,
    receipt: &Receipt,
) {
    let target = app.root.join("restarted.bin");
    let restarted = Receipt {
        kind: "audio",
        identity: "restarted".into(),
        variant: "fixture".into(),
    };
    app.media
        .store
        .publish(stage, &target, &restarted, cancel)
        .await
        .unwrap();
    assert!(
        app.media
            .store
            .verify(&target, &restarted, cancel)
            .await
            .unwrap()
    );
    assert!(app.media.store.verify(done, receipt, cancel).await.unwrap());
}
