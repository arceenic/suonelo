use std::sync::Arc;

use serde::Deserialize;

use super::Target;
use crate::{
    app::App,
    error::{AppError, Result},
    qobuz::explore::{EXPLORE_PAGE_SIZE, ExploreCategory},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtworkPinRequest {
    pub category: ExploreCategory,
    pub ids: Vec<String>,
}

/// Geometry-derived root viewport pins are restricted to known root-page membership.
pub async fn pin_viewport(app: &Arc<App>, request: ArtworkPinRequest) -> Result<()> {
    if request.ids.len() > EXPLORE_PAGE_SIZE {
        return Err(AppError::invalid("explore", "Too many artwork pins."));
    }
    let (account, targets) = {
        let state = app.state();
        state.ensure_open()?;
        let account = state.fingerprint.clone().ok_or_else(super::super::stale)?;
        let targets = state
            .explore
            .root_artwork_targets(request.category, &request.ids)?;
        (account, targets)
    };
    let storage = app.storage.clone();
    tokio::task::spawn_blocking(move || {
        storage.with_db(|db| {
            let tx = db.transaction().map_err(AppError::database)?;
            let category = super::super::cache::category_key(request.category);
            tx.prepare_cached(
                "DELETE FROM explore_artwork_pins WHERE account_fp=?1 AND category=?2",
            )
            .map_err(AppError::database)?
            .execute(rusqlite::params![account, category])
            .map_err(AppError::database)?;
            {
                let mut stmt = tx
                    .prepare_cached("INSERT OR IGNORE INTO explore_artwork_pins VALUES (?1,?2,?3)")
                    .map_err(AppError::database)?;
                for target in targets {
                    stmt.execute(rusqlite::params![account, category, target.source()])
                        .map_err(AppError::database)?;
                }
            }
            tx.commit().map_err(AppError::database)
        })
    })
    .await
    .map_err(AppError::task)?
}

pub(in crate::explore) fn root_targets(
    items: &[crate::qobuz::explore::ExploreItem],
    ids: &[String],
) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    for id in ids {
        let item = items
            .iter()
            .take(EXPLORE_PAGE_SIZE)
            .find(|item| item.id == *id)
            .ok_or_else(|| {
                AppError::invalid(
                    "explore",
                    "Artwork pins must belong to the current root page.",
                )
            })?;
        if let Some(target) = item
            .artwork
            .as_deref()
            .and_then(|url| Target::new(url, item.kind, false))
        {
            targets.push(target);
        }
    }
    Ok(targets)
}
