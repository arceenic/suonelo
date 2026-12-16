pub mod activity;
mod artists;
mod candidates;
mod catalog;
mod detail;
mod genres;
mod rank;
pub mod recent;
mod session;
mod submit;
pub mod suggest;
#[cfg(test)]
mod tests;
mod tokens;

pub use detail::{DetailRequest, DetailResult, artwork, detail};
pub use genres::{Genre, genres};
pub use session::{Action, Query, Session, Snapshot};
pub use submit::{Review, Submission, SubmissionReport, commit, prepare};

use crate::{
    app::App,
    error::{AppError, Result},
    qobuz::{
        Credentials,
        search::{Id, Kind},
    },
};
use catalog::Catalog;
use genres::is_valid_genre;
use rank::Scores;
use session::{Budget, ROW_LIMIT, account, history, public_error, stale};
use std::{collections::HashSet, sync::Arc};
use tokio_util::sync::CancellationToken;

fn init_catalog(
    app: &App,
    request: &Query,
    words: Vec<String>,
    genres: HashSet<u32>,
) -> Result<(Catalog, CancellationToken, Option<Credentials>)> {
    let mut state = app.state();
    state.ensure_open()?;
    let stop = state.search.start(request.sequence)?;
    let account = if words.is_empty() {
        None
    } else {
        Some(account(&state)?)
    };
    let catalog = match request.action {
        Action::Start => Catalog::new(
            request.generation,
            request.query.clone(),
            words,
            genres,
            request.sort,
        ),
        Action::Filter | Action::Sort | Action::More | Action::Retry => {
            let previous = state
                .search
                .catalog
                .as_ref()
                .filter(|catalog| catalog.query == request.query)
                .ok_or_else(stale)?;
            if !matches!(request.action, Action::Filter)
                && previous.generation != request.generation
            {
                return Err(stale());
            }
            let mut catalog = previous.clone();
            catalog.generation = request.generation;
            catalog.sort = request.sort;
            if matches!(request.action, Action::Filter) {
                catalog.genres = genres;
                catalog.details.clear();
            }
            catalog
        }
    };
    Ok((catalog, stop, account))
}

async fn run_query_network(
    app: &App,
    account: &Credentials,
    budget: &Budget,
    catalog: &mut Catalog,
    request: &Query,
) -> Result<()> {
    if matches!(request.action, Action::Start) {
        match budget
            .request(
                app,
                account,
                app.qobuz.search_catalog(&catalog.query, account),
            )
            .await
        {
            Ok(groups) => {
                for (kind, page) in groups {
                    let candidates = &mut catalog.groups[&kind];
                    match page {
                        Ok(page) => candidates.push(page),
                        Err(error) => candidates.fail(public_error(error)),
                    }
                }
            }
            Err(error) => {
                for candidates in catalog.groups.values_mut() {
                    candidates.fail(error.clone());
                }
            }
        }
    }
    let source = catalog.page_source(request.kind);
    let group = &catalog.groups[&source];
    let offset = group.offset;
    let refill = match request.action {
        Action::More => {
            if group.cursor.is_none() || group.cursor != request.cursor {
                return Err(stale());
            }
            true
        }
        Action::Retry => group.error.is_some(),
        Action::Start | Action::Filter => {
            group.cursor.is_some() && !catalog.has_at_least(request.kind, 5)
        }
        Action::Sort => false,
    };
    if refill {
        let page = budget
            .request(
                app,
                account,
                app.qobuz
                    .search_page(&catalog.query, source, offset, account),
            )
            .await;
        let group = &mut catalog.groups[&source];
        match page {
            Ok(page) => group.push(page),
            Err(error) => group.fail(error),
        }
    }
    if !matches!(request.action, Action::Sort) && catalog.targeted.len() < ROW_LIMIT {
        enrich(app, account, budget, catalog, request.kind).await;
    }
    Ok(())
}

pub async fn query(app: &App, request: Query) -> Result<Snapshot> {
    if request.query.len() > 2048 || request.genres.len() > genres().len() {
        return Err(AppError::invalid(
            "search",
            "The search query or filter is too large.",
        ));
    }
    let genres: HashSet<_> = request.genres.iter().copied().collect();
    if genres.iter().any(|id| !is_valid_genre(*id)) {
        return Err(AppError::invalid(
            "search",
            "An unknown genre was selected.",
        ));
    }
    let words = rank::words(&request.query);
    let (mut catalog, stop, account) = init_catalog(app, &request, words, genres)?;
    let budget = Budget::new(stop);
    if let Some(account) = &account {
        run_query_network(app, account, &budget, &mut catalog, &request).await?;
    }
    let (scores, history_count, history_error) = history(app);
    let result = catalog.snapshot(&scores, history_count, history_error);
    let mut state = app.state();
    state.search.check(request.sequence)?;
    state.search.catalog = Some(catalog);
    Ok(result)
}

fn enrich_target_key(catalog: &Catalog, kind: Kind) -> Option<Id> {
    catalog.groups[&Kind::Track]
        .rows
        .values()
        .filter_map(|track| {
            let release = track.row.release.as_ref()?;
            let key = Id {
                kind: Kind::Album,
                id: release.clone(),
            };
            let needs_parent = track
                .row
                .parent
                .as_ref()
                .is_none_or(|parent| parent.credits.is_empty() || parent.genre_id.is_none());
            (needs_parent
                && !catalog.relationships.contains_key(release)
                && !catalog.targeted.contains(&key))
            .then_some(key)
        })
        .min_by(|a, b| a.id.cmp(&b.id))
        .or_else(|| {
            if kind != Kind::Track || catalog.rows(kind, &Scores::new()).len() >= 5 {
                return None;
            }
            catalog
                .rows(Kind::Album, &Scores::new())
                .into_iter()
                .find(|album| !catalog.targeted.contains(&album.key))
                .map(|album| album.key)
        })
}

async fn enrich(
    app: &App,
    account: &Credentials,
    budget: &Budget,
    catalog: &mut Catalog,
    kind: Kind,
) {
    let Some(key) = enrich_target_key(catalog, kind) else {
        return;
    };
    match budget
        .request(app, account, app.qobuz.search_detail(&key, 0, account))
        .await
    {
        Ok((album, tracks)) => {
            catalog
                .relationships
                .insert(key.id.clone(), Arc::new(candidates::IndexedRow::new(album)));
            catalog.targeted.insert(key);
            if kind == Kind::Track
                && let Some(tracks) = tracks
            {
                let candidates = &mut catalog.groups[&Kind::Track];
                for row in tracks.rows {
                    if candidates.rows.len() < ROW_LIMIT
                        || candidates.rows.contains_key(&row.key.id)
                    {
                        candidates.insert_row(row);
                    }
                }
            }
        }
        Err(error) => {
            let group = &mut catalog.groups[&kind];
            if group.error.is_none() {
                group.fail(error);
            }
        }
    }
}

pub fn clear_history(app: &App) -> Result<String> {
    let state = app.state();
    state.ensure_open()?;
    Ok(app.storage.reset_search_activity()?.to_string())
}
