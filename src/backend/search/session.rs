use super::{
    catalog::Catalog,
    rank::{Scores, Sort},
    submit,
};
use crate::{
    app::App,
    error::{AppError, Result},
    qobuz::{
        Credentials, QobuzError,
        search::{Kind, Row},
    },
};
use serde::{Deserialize, Serialize, ser::SerializeMap};
use std::{future::Future, ops::Index, time::Duration};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

pub(super) const ROW_LIMIT: usize = 400;
pub(super) const DETAIL_LIMIT: usize = 8;
const TIME_LIMIT: Duration = Duration::from_secs(8);

#[derive(Default)]
pub struct Session {
    sequence: u64,
    cancel: CancellationToken,
    suggest_seq: u64,
    suggest_cancel: CancellationToken,
    pub(super) catalog: Option<Catalog>,
    pub(super) review: Option<submit::Prepared>,
}

impl Session {
    pub fn invalidate(&mut self) {
        self.cancel.cancel();
        self.suggest_cancel.cancel();
        self.catalog = None;
        self.review = None;
    }

    pub fn cancel(&mut self, sequence: u64) {
        if sequence > self.sequence {
            self.sequence = sequence;
            self.cancel.cancel();
            self.review = None;
        }
    }

    pub fn cancel_suggest(&mut self, sequence: u64) {
        if sequence > self.suggest_seq {
            self.suggest_seq = sequence;
            self.suggest_cancel.cancel();
        }
    }

    pub(super) fn start_suggest(&mut self, sequence: u64) -> Result<CancellationToken> {
        if sequence <= self.suggest_seq {
            return Err(stale());
        }
        self.cancel_suggest(sequence);
        self.suggest_cancel = CancellationToken::new();
        Ok(self.suggest_cancel.clone())
    }

    pub(super) fn check_suggest(&self, sequence: u64) -> Result<()> {
        if sequence != self.suggest_seq || self.suggest_cancel.is_cancelled() {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn start(&mut self, sequence: u64) -> Result<CancellationToken> {
        if sequence <= self.sequence {
            return Err(stale());
        }
        self.cancel(sequence);
        self.cancel = CancellationToken::new();
        Ok(self.cancel.clone())
    }

    pub(super) fn check(&self, sequence: u64) -> Result<()> {
        if sequence != self.sequence || self.cancel.is_cancelled() {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn catalog(&self, generation: u64) -> Result<&Catalog> {
        self.catalog
            .as_ref()
            .filter(|catalog| catalog.generation == generation)
            .ok_or_else(stale)
    }
}

pub(super) fn stale() -> AppError {
    AppError::new(
        "search_cancelled",
        "search",
        "This search request was superseded.",
        false,
    )
}

pub(super) fn new_token() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Filter,
    Sort,
    More,
    Retry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub(super) sequence: u64,
    pub(super) generation: u64,
    pub(crate) query: String,
    pub(crate) genres: Vec<u32>,
    pub(crate) sort: Sort,
    pub(crate) kind: Kind,
    pub(crate) action: Action,
    pub(crate) cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Group {
    pub(super) rows: Vec<Row>,
    pub(super) count: usize,
    pub(super) cursor: Option<String>,
    pub(super) provider_total: Option<usize>,
    pub(super) limited: bool,
    pub(super) error: Option<AppError>,
}

pub(super) struct SnapshotGroups(pub(super) [Group; 3]);

impl Index<&Kind> for SnapshotGroups {
    type Output = Group;

    fn index(&self, kind: &Kind) -> &Self::Output {
        &self.0[kind.index()]
    }
}

impl Serialize for SnapshotGroups {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        for kind in Kind::ALL {
            map.serialize_entry(kind.name(), &self.0[kind.index()])?;
        }
        map.end()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub(super) generation: u64,
    pub(super) groups: SnapshotGroups,
    pub(super) history: usize,
    pub(super) history_error: Option<AppError>,
}

pub(super) struct Budget {
    pub(super) stop: CancellationToken,
    pub(super) deadline: Instant,
}

impl Budget {
    pub(super) fn new(stop: CancellationToken) -> Self {
        Self {
            stop,
            deadline: Instant::now() + TIME_LIMIT,
        }
    }

    pub(super) async fn request<T>(
        &self,
        app: &App,
        account: &Credentials,
        work: impl Future<Output = std::result::Result<T, QobuzError>>,
    ) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Err(stale()),
            result = timeout_at(self.deadline, work) => match result {
                Ok(result) => result.map_err(public_error),
                Err(_) if app.qobuz.recovery_status(Some(account)).cooldown_seconds.is_some() => Err(rate_limited()),
                Err(_) => Err(AppError::new("search_timeout", "search", "Qobuz search took too long. Try again.", true)),
            },
        }
    }
}

fn rate_limited() -> AppError {
    AppError::new(
        "rate_limit",
        "search",
        "Qobuz is limiting requests. Wait a moment and retry.",
        true,
    )
}

pub(super) fn public_error(error: QobuzError) -> AppError {
    let message = match error.code {
        "invalid_token" | "account_rejected" => {
            "Qobuz rejected this account. Check Account settings."
        }
        "rate_limit" => return rate_limited(),
        "network" | "api_timeout" => "Could not reach Qobuz. Check the connection and retry.",
        "resource_unavailable" => "This catalog item is unavailable for the current account.",
        _ => "Qobuz could not return these catalog results. Try again.",
    };
    AppError::new(error.code, "search", message, error.retryable)
}

pub(super) fn account(state: &crate::app::AppState) -> Result<Credentials> {
    state.account.clone().ok_or_else(|| {
        AppError::new(
            "search_account",
            "search",
            "Validate a Qobuz account in Settings to search the catalog.",
            false,
        )
    })
}

pub(super) fn history(app: &App) -> (Scores, usize, Option<AppError>) {
    match app.storage.search_scores() {
        Ok((scores, count)) => (scores, count, None),
        Err(error) => (Scores::new(), 0, Some(error)),
    }
}
