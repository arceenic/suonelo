use super::Managed;
use crate::{error::Result, lyrics_preview::LyricsPreviewDto};

#[tauri::command]
pub async fn read_track_lyrics(
    app: Managed<'_>,
    job_id: u64,
    file_id: u64,
) -> Result<LyricsPreviewDto> {
    crate::lyrics_preview::load_track_lyrics(app.inner(), &app.lyrics_preview, job_id, file_id)
        .await
}
