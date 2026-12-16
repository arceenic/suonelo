use super::{
    candidates::Detail,
    catalog::Catalog,
    rank::Scores,
    session::{Budget, DETAIL_LIMIT, Group, account, history, stale},
};
use crate::{
    app::App,
    error::{AppError, Result},
    qobuz::{
        Credentials,
        search::{Id, Kind, Row},
    },
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRequest {
    pub(super) sequence: u64,
    pub(super) generation: u64,
    pub(super) key: Id,
    pub(super) cursor: Option<String>,
    pub(super) retry: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailResult {
    row: Row,
    pub(super) group: Group,
}

fn find_detail_entry(catalog: &mut Catalog, key: &Id) -> (Option<Detail>, bool) {
    let mut track_rows = None;
    let initial = catalog
        .rows(key.kind, &Scores::new())
        .into_iter()
        .find(|row| row.key == *key)
        .or_else(|| {
            catalog
                .details
                .keys()
                .filter(|k| k.kind == Kind::Artist)
                .find_map(|artist| {
                    catalog
                        .detail_rows(artist, &Scores::new())
                        .into_iter()
                        .find(|row| row.key == *key)
                })
        })
        .or_else(|| {
            track_rows
                .get_or_insert_with(|| catalog.rows(Kind::Track, &Scores::new()))
                .iter()
                .find_map(|track| {
                    track
                        .parent
                        .as_ref()
                        .filter(|row| row.key == *key)
                        .map(|row| (**row).clone())
                })
        });
    let detail = catalog
        .details
        .remove(key)
        .or_else(|| initial.map(|row| Detail::new(row, Default::default())));
    let linked = key.kind == Kind::Album
        && track_rows
            .get_or_insert_with(|| catalog.rows(Kind::Track, &Scores::new()))
            .iter()
            .any(|track| track.release.as_deref() == Some(key.id.as_str()));
    (detail, linked)
}

async fn fetch_detail_if_needed(
    app: &App,
    account: &Credentials,
    stop: CancellationToken,
    key: &Id,
    request: &DetailRequest,
    detail: &mut Option<Detail>,
) -> Result<()> {
    if request.cursor.is_none()
        && !request.retry
        && detail
            .as_ref()
            .is_some_and(|d| d.pages.total.is_some() || d.pages.offset != 0)
    {
        return Ok(());
    }
    let budget = Budget::new(stop);
    let offset = detail.as_ref().map_or(0, |d| d.pages.offset);
    match budget
        .request(app, account, app.qobuz.search_detail(key, offset, account))
        .await
    {
        Ok((row, page)) => {
            let pages = detail.take().map_or_else(Default::default, |d| d.pages);
            let entry = detail.insert(Detail::new(row, pages));
            if let Some(page) = page {
                entry.pages.push(page);
            }
            Ok(())
        }
        Err(error) => {
            if let Some(entry) = detail {
                entry.pages.fail(error);
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

pub async fn detail(app: &App, request: DetailRequest) -> Result<DetailResult> {
    if !request.key.valid() || request.key.kind == Kind::Track {
        return Err(AppError::invalid(
            "search",
            "Choose a release or artist to open.",
        ));
    }
    let (mut catalog, stop, account) = {
        let mut state = app.state();
        state.ensure_open()?;
        let stop = state.search.start(request.sequence)?;
        (
            state.search.catalog(request.generation)?.clone(),
            stop,
            account(&state)?,
        )
    };
    let key = request.key.clone();
    let (mut detail, linked) = find_detail_entry(&mut catalog, &key);
    if detail.is_none() && !linked {
        return Err(stale());
    }
    if request.cursor.is_some()
        && request.cursor.as_ref() != detail.as_ref().and_then(|d| d.pages.cursor.as_ref())
    {
        return Err(stale());
    }
    fetch_detail_if_needed(app, &account, stop, &key, &request, &mut detail).await?;
    let detail = detail.ok_or_else(stale)?;
    if catalog.details.len() >= DETAIL_LIMIT
        && let Some(remove) = catalog
            .details
            .keys()
            .find(|id| id.kind == Kind::Album)
            .or_else(|| catalog.details.keys().next())
            .cloned()
    {
        catalog.details.remove(&remove);
    }
    catalog.details.insert(key.clone(), detail.clone());
    let (scores, _, _) = history(app);
    let rows = catalog.detail_rows(&key, &scores);
    let group = Group {
        count: rows.len(),
        rows,
        cursor: detail.pages.cursor,
        limited: detail.pages.limited,
        error: detail.pages.error,
        provider_total: detail.pages.total,
    };
    let query_to_record = catalog.query.clone();
    {
        let mut state = app.state();
        state.search.check(request.sequence)?;
        state.search.catalog = Some(catalog);
    }
    let _ = app.storage.record_recent_search(&query_to_record);
    Ok(DetailResult {
        row: (*detail.row.row).clone(),
        group,
    })
}

pub async fn artwork(app: &App, generation: u64, key: Id) -> Result<Option<String>> {
    let (url, cancel) = {
        let state = app.state();
        let catalog = state.search.catalog(generation)?;
        (
            catalog.lookup_artwork(&key).map(str::to_owned),
            state.account_cancel.clone(),
        )
    };
    let Some(url) = url else {
        return Ok(None);
    };
    let image = tokio::select! {
        _ = cancel.cancelled() => return Err(stale()),
        image = app.media.thumbnail(&url) => image,
    };
    app.state().search.catalog(generation)?;
    Ok(image.map(|value| value.as_ref().to_owned()))
}
