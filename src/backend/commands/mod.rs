pub(crate) mod account;
pub(crate) mod bookmarks;
pub(crate) mod debug_log;
pub(crate) mod explore;
mod handler;
pub(crate) mod lyrics;
pub(crate) mod player;
pub(crate) mod queue;
pub(crate) mod search;
pub(crate) mod settings;
mod settings_log;
pub(crate) mod system;

pub(crate) use handler::application_handler;

use crate::{
    app::App,
    error::{AppError, Result},
};
use std::sync::Arc;
use tauri::State;

pub(crate) type Managed<'a> = State<'a, Arc<App>>;

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(AppError::task)?
}

#[cfg(test)]
mod tests;
