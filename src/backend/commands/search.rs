use super::{Managed, blocking};
use crate::error::Result;

#[tauri::command]
pub fn search_genres() -> &'static [crate::search::Genre] {
    crate::search::genres()
}

#[tauri::command]
pub async fn search_query(
    app: Managed<'_>,
    request: crate::search::Query,
) -> Result<crate::search::Snapshot> {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
    let log_meta = app.debug_log.allows(DebugLogVerbosity::Minimal).then(|| {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "query".to_owned(),
            serde_json::Value::String(request.query.clone()),
        );
        fields.insert(
            "kind".to_owned(),
            serde_json::Value::String(format!("{:?}", request.kind).to_ascii_lowercase()),
        );
        fields.insert(
            "sort".to_owned(),
            serde_json::Value::String(format!("{:?}", request.sort).to_ascii_lowercase()),
        );
        if !request.genres.is_empty() {
            fields.insert("genres".to_owned(), serde_json::json!(request.genres));
        }
        if app.debug_log.allows(DebugLogVerbosity::Verbose) {
            fields.insert(
                "action".to_owned(),
                serde_json::Value::String(format!("{:?}", request.action).to_ascii_lowercase()),
            );
            if let Some(cursor) = &request.cursor {
                fields.insert(
                    "cursor".to_owned(),
                    serde_json::Value::String(cursor.clone()),
                );
            }
        }
        (fields, std::time::Instant::now())
    });
    let result = crate::search::query(&app, request).await;
    if let Some((mut fields, started)) = log_meta {
        fields.insert(
            "durationMs".to_owned(),
            serde_json::Value::from(started.elapsed().as_millis() as u64),
        );
        match &result {
            Ok(snap) => {
                if let Ok(val) = serde_json::to_value(snap)
                    && let Some(groups) = val.get("groups").and_then(serde_json::Value::as_object)
                {
                    let total: u64 = groups
                        .values()
                        .filter_map(|g| g.get("count").and_then(serde_json::Value::as_u64))
                        .sum();
                    fields.insert("resultCount".to_owned(), serde_json::Value::from(total));
                }
                app.debug_log.record(
                    LogStatus::Info,
                    LogCategory::Search,
                    DebugLogVerbosity::Minimal,
                    "Catalog search completed",
                    None,
                    Some(fields),
                );
            }
            Err(err) => {
                let status = if matches!(err.code, "search_cancelled" | "search_timeout") {
                    LogStatus::Warning
                } else {
                    LogStatus::Error
                };
                app.debug_log.record(
                    status,
                    LogCategory::Search,
                    DebugLogVerbosity::Minimal,
                    "Catalog search failed",
                    Some(err.message.clone()),
                    Some(fields),
                );
            }
        }
    }
    result
}

#[tauri::command]
pub fn search_cancel(app: Managed<'_>, sequence: u64) {
    app.state().search.cancel(sequence);
}

#[tauri::command]
pub async fn search_detail(
    app: Managed<'_>,
    request: crate::search::DetailRequest,
) -> Result<crate::search::DetailResult> {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
    let started = app
        .debug_log
        .allows(DebugLogVerbosity::Standard)
        .then(std::time::Instant::now);
    let result = crate::search::detail(&app, request).await;
    if let Some(started) = started {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "durationMs".to_owned(),
            serde_json::Value::from(started.elapsed().as_millis() as u64),
        );
        let (status, summary) = match &result {
            Ok(_) => (LogStatus::Info, None),
            Err(err) => (
                if err.code == "search_cancelled" {
                    LogStatus::Warning
                } else {
                    LogStatus::Error
                },
                Some(err.message.clone()),
            ),
        };
        app.debug_log.record(
            status,
            LogCategory::Search,
            DebugLogVerbosity::Standard,
            "Search detail lookup",
            summary,
            Some(fields),
        );
    }
    result
}

#[tauri::command]
pub async fn search_artwork(
    app: Managed<'_>,
    generation: u64,
    key: crate::qobuz::search::Id,
) -> Result<Option<String>> {
    crate::search::artwork(&app, generation, key).await
}

#[tauri::command]
pub async fn clear_search_history(app: Managed<'_>) -> Result<String> {
    let app = app.inner().clone();
    blocking(move || crate::search::clear_history(&app)).await
}

#[tauri::command]
pub fn prepare_search_submission(
    app: Managed<'_>,
    request: crate::search::Submission,
) -> Result<crate::search::Review> {
    crate::search::prepare(&app, request)
}

#[tauri::command]
pub async fn commit_search_submission(
    app: Managed<'_>,
    token: String,
) -> Result<crate::search::SubmissionReport> {
    let app = app.inner().clone();
    blocking(move || crate::search::commit(&app, token)).await
}

#[tauri::command]
pub async fn list_recent_searches(
    app: Managed<'_>,
) -> Result<Vec<crate::search::recent::RecentSearch>> {
    let app = app.inner().clone();
    blocking(move || {
        app.state().ensure_open()?;
        app.storage.list_recent_searches()
    })
    .await
}

#[tauri::command]
pub async fn record_recent_search(app: Managed<'_>, query: String) -> Result<()> {
    let app = app.inner().clone();
    blocking(move || {
        app.state().ensure_open()?;
        app.storage.record_recent_search(&query)
    })
    .await
}

#[tauri::command]
pub async fn remove_recent_search(app: Managed<'_>, query: String) -> Result<()> {
    let app = app.inner().clone();
    blocking(move || {
        app.state().ensure_open()?;
        app.storage.remove_recent_search(&query)
    })
    .await
}

#[tauri::command]
pub async fn clear_recent_searches(app: Managed<'_>) -> Result<()> {
    let app = app.inner().clone();
    blocking(move || {
        app.state().ensure_open()?;
        app.storage.clear_recent_searches()
    })
    .await
}

#[tauri::command]
pub async fn search_suggest(
    app: Managed<'_>,
    sequence: u64,
    query: String,
) -> Result<Vec<crate::search::suggest::Suggestion>> {
    use crate::debug_log::{DebugLogVerbosity, LogCategory, LogStatus};
    let meta = app
        .debug_log
        .allows(DebugLogVerbosity::Standard)
        .then(|| (query.clone(), std::time::Instant::now()));
    let result = crate::search::suggest::suggest(&app, sequence, query).await;
    if let Some((q, started)) = meta {
        let mut fields = serde_json::Map::new();
        fields.insert("query".to_owned(), serde_json::Value::String(q));
        fields.insert(
            "durationMs".to_owned(),
            serde_json::Value::from(started.elapsed().as_millis() as u64),
        );
        let (status, summary) = match &result {
            Ok(items) => {
                fields.insert(
                    "resultCount".to_owned(),
                    serde_json::Value::from(items.len()),
                );
                (LogStatus::Info, None)
            }
            Err(err) => (
                if err.code == "search_cancelled" {
                    LogStatus::Warning
                } else {
                    LogStatus::Error
                },
                Some(err.message.clone()),
            ),
        };
        app.debug_log.record(
            status,
            LogCategory::Search,
            DebugLogVerbosity::Standard,
            "Search suggest request",
            summary,
            Some(fields),
        );
    }
    result
}

#[tauri::command]
pub fn search_suggest_cancel(app: Managed<'_>, sequence: u64) {
    app.state().search.cancel_suggest(sequence);
}
