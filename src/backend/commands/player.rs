use super::{Managed, blocking};
use crate::error::Result;
use crate::player::dto::{AudioDeviceDto, PlayerEvent, PlayerGainAck, PlayerSnapshot};
use tauri::ipc::Channel;

#[tauri::command]
pub fn player_snapshot(app: Managed<'_>) -> PlayerSnapshot {
    app.player.snapshot()
}

#[tauri::command]
pub async fn player_list_devices(app: Managed<'_>) -> Result<Vec<AudioDeviceDto>> {
    let app = app.inner().clone();
    blocking(move || app.player.devices()).await
}

#[tauri::command]
pub async fn player_play_release_track(
    app: Managed<'_>,
    job_id: u64,
    file_id: u64,
) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.play_release_from(&app, job_id, file_id)).await
}

#[tauri::command]
pub async fn player_toggle_pause(app: Managed<'_>) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.toggle_pause()).await
}

#[tauri::command]
pub async fn player_seek(app: Managed<'_>, position_ms: u64) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.seek(position_ms)).await
}

#[tauri::command]
pub async fn player_next(app: Managed<'_>) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.next()).await
}

#[tauri::command]
pub async fn player_previous(app: Managed<'_>) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.previous()).await
}

#[tauri::command]
pub async fn player_stop(app: Managed<'_>) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.stop()).await
}

#[tauri::command]
pub async fn player_set_volume(
    app: Managed<'_>,
    volume: f32,
    persist: Option<bool>,
) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || {
        app.player
            .set_volume_with_persist(Some(&app), volume, persist.unwrap_or(true))
    })
    .await
}

#[tauri::command]
pub fn player_set_transient_volume(app: Managed<'_>, volume: f32) -> Result<PlayerGainAck> {
    app.player.set_transient_volume(volume)
}

#[tauri::command]
pub async fn player_track_artwork(
    app: Managed<'_>,
    job_id: u64,
    file_id: u64,
) -> Result<Option<String>> {
    let app = app.inner().clone();
    blocking(move || app.player.track_artwork(&app, job_id, file_id)).await
}

#[tauri::command]
pub async fn player_set_output(
    app: Managed<'_>,
    device: Option<String>,
    bit_perfect: bool,
) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.set_output(Some(&app), device, bit_perfect)).await
}

#[tauri::command]
pub async fn subscribe_player(
    app: Managed<'_>,
    channel: Channel<PlayerEvent>,
) -> Result<PlayerSnapshot> {
    let app = app.inner().clone();
    blocking(move || app.player.subscribe(&app, channel)).await
}
