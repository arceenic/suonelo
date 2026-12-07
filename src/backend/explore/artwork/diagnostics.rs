use crate::{
    app::App,
    error::{AppError, Result},
    explore::{artwork_store::MAX_ENCODED_BYTES, artwork_worker::WorkerSnapshot},
};
use serde::Serialize;
use std::sync::Arc;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArtworkDiagnostics {
    worker: WorkerSnapshot,
    encoded_bytes: i64,
    pinned_encoded_bytes: i64,
    leased_encoded_bytes: i64,
    protected_over_budget_bytes: i64,
    byte_budget: i64,
    physical_owners: usize,
    network_active: usize,
    foreground_io_active: usize,
    source_io_micros: u64,
    network_fetch_micros: u64,
    sqlite_publish_micros: u64,
}

pub(crate) async fn snapshot(app: &Arc<App>) -> Result<ArtworkDiagnostics> {
    let permit = app
        .explore_artwork
        .io
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| super::super::stale())?;
    let storage = app.storage.clone();
    let (encoded, pinned, leased) = app
        .tasks
        .spawn_blocking(move || {
            let _permit = permit;
            storage.with_db(|db| {
                db.query_row(
                    "SELECT COALESCE(SUM(v.byte_len),0),
            COALESCE(SUM(CASE WHEN s.pinned=1 THEN v.byte_len ELSE 0 END),0),
            COALESCE(SUM(CASE WHEN s.pinned=0 AND s.lease_until>?1 THEN v.byte_len ELSE 0 END),0)
            FROM explore_artwork_variants v JOIN explore_artwork_sets s
            ON s.account_fp=v.account_fp AND s.source_hash=v.source_hash",
                    [super::super::cache::now_secs()],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)?,
                        ))
                    },
                )
                .map_err(AppError::database)
            })
        })
        .await
        .map_err(AppError::task)??;
    Ok(ArtworkDiagnostics {
        worker: app.explore_artwork.cpu.snapshot(),
        encoded_bytes: encoded,
        pinned_encoded_bytes: pinned,
        leased_encoded_bytes: leased,
        protected_over_budget_bytes: (pinned + leased - MAX_ENCODED_BYTES).max(0),
        byte_budget: MAX_ENCODED_BYTES,
        physical_owners: 16 - app.explore_artwork.owners.available_permits(),
        network_active: 4 - app.explore_artwork.network.available_permits(),
        foreground_io_active: 16 - app.explore_artwork.io.available_permits(),
        source_io_micros: app
            .explore_artwork
            .source_micros
            .load(std::sync::atomic::Ordering::Relaxed),
        network_fetch_micros: app
            .explore_artwork
            .fetch_micros
            .load(std::sync::atomic::Ordering::Relaxed),
        sqlite_publish_micros: app
            .explore_artwork
            .commit_micros
            .load(std::sync::atomic::Ordering::Relaxed),
    })
}
