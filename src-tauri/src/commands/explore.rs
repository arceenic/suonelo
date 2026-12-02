use super::{Managed, blocking};
use crate::{
    error::Result,
    explore::{
        ExploreDetail, ExploreDetailRequest, ExploreFeed, ExploreFeedRequest,
        ExploreSubmissionReport, ExploreSubmissionRequest,
    },
    qobuz::explore::{ExploreCategory, ExploreItemKind},
};

#[tauri::command]
pub async fn explore_feed(
    app: Managed<'_>,
    request: ExploreFeedRequest,
) -> Result<ExploreFeed> {
    crate::explore::feed(app.inner(), request).await
}

#[tauri::command]
pub async fn explore_empty_categories(
    app: Managed<'_>,
    genres: Option<Vec<u32>>,
) -> Result<Vec<ExploreCategory>> {
    crate::explore::empty_categories(&app, genres.unwrap_or_default()).await
}

#[tauri::command]
pub async fn explore_detail(
    app: Managed<'_>,
    request: ExploreDetailRequest,
) -> Result<ExploreDetail> {
    crate::explore::detail(&app, request).await
}

#[tauri::command]
pub async fn explore_artwork(
    app: Managed<'_>,
    kind: ExploreItemKind,
    id: String,
    hires: Option<bool>,
) -> Result<Option<String>> {
    crate::explore::artwork(&app, kind, id, hires.unwrap_or(false)).await
}

#[tauri::command]
pub async fn explore_submit(
    app: Managed<'_>,
    request: ExploreSubmissionRequest,
) -> Result<ExploreSubmissionReport> {
    let app = app.inner().clone();
    blocking(move || crate::explore::submit(&app, request)).await
}
