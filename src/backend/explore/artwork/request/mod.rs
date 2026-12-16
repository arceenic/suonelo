mod work;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{ArtworkService, ExploreArtwork, Flight, Target, serving};
use crate::{
    app::App,
    error::Result,
    explore::{
        artwork_store::{self, StoredSet},
        stale,
    },
    qobuz::explore::ExploreItemKind,
};
use work::Work;

struct JoinedFlight {
    identity: i64,
    foreground: Arc<AtomicBool>,
    hires: Arc<AtomicBool>,
}

pub async fn artwork(
    app: &Arc<App>,
    kind: ExploreItemKind,
    id: String,
    detail: bool,
) -> Result<Option<ExploreArtwork>> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let (target, epoch, session, account, account_cancel) = {
        let state = app.state();
        state.ensure_open()?;
        let Some(account) = state.fingerprint.clone() else {
            return Ok(None);
        };
        let target = state
            .explore
            .artwork_target(kind, &id, detail)
            .and_then(|(url, shared_hires)| Target::new(&url, kind, detail || shared_hires));
        (
            target,
            state.account_epoch,
            state.explore.artwork_session(),
            account,
            state.account_cancel.clone(),
        )
    };
    let Some(target) = target else {
        return Ok(None);
    };
    let source = target.source.clone();
    let expected_url = target.url.clone();
    record_artwork_membership(
        app,
        kind,
        &id,
        detail,
        &admission,
        &account_cancel,
        &account,
        &source,
    )
    .await?;
    let set = ensure(app, target, epoch, true).await?;
    let state = app.state();
    if admission.cancel.is_cancelled()
        || !app.lifecycle.current(admission.cycle)
        || state.account_epoch != epoch
        || state.explore.artwork_session() != session
        || state.explore.artwork_url_ref(kind, &id, detail) != Some(expected_url.as_str())
    {
        return Err(stale());
    }
    Ok(set.map(|set| serving::descriptor(&session, epoch, &source, set)))
}

#[expect(clippy::too_many_arguments)]
async fn record_artwork_membership(
    app: &Arc<App>,
    kind: ExploreItemKind,
    id: &str,
    detail: bool,
    admission: &crate::lifecycle::Admission,
    account_cancel: &CancellationToken,
    account: &str,
    source: &Arc<str>,
) -> Result<()> {
    let permit = tokio::select! {
        biased;
        _ = admission.cancel.cancelled() => return Err(stale()),
        _ = account_cancel.cancelled() => return Err(stale()),
        _ = app.stop.cancelled() => return Err(stale()),
        permit = app.explore_artwork.io.clone().acquire_owned() => permit.ok().ok_or_else(stale)?,
    };
    if admission.cancel.is_cancelled() || account_cancel.is_cancelled() || app.stop.is_cancelled() {
        return Err(stale());
    }
    let storage = app.storage.clone();
    let account = account.to_owned();
    let source = source.clone();
    let item_key = super::key(kind, id);
    let _ = app
        .tasks
        .spawn_blocking(move || {
            let _permit = permit;
            storage.with_db(|db| {
                artwork_store::record_membership(
                    db,
                    &account,
                    &item_key,
                    if detail { "detail" } else { "card" },
                    &source,
                )
                .map_err(crate::error::AppError::database)
            })
        })
        .await;
    Ok(())
}

pub(super) async fn ensure(
    app: &Arc<App>,
    target: Target,
    epoch: u64,
    foreground: bool,
) -> Result<Option<StoredSet>> {
    let admission = app.lifecycle.speculative_admission().ok_or_else(stale)?;
    let (account, account_cancel) = {
        let state = app.state();
        if state.closing || state.account_epoch != epoch {
            return Err(stale());
        }
        let Some(account) = state.fingerprint.clone() else {
            return Ok(None);
        };
        (account, state.account_cancel.clone())
    };
    let source = target.source.clone();
    let (mut receiver, owner) = join(
        &app.explore_artwork,
        epoch,
        &source,
        foreground,
        target.hires,
        &admission.cancel,
    )?;
    if let Some(joined) = owner {
        spawn_owner_task(
            app,
            target,
            account,
            account_cancel.clone(),
            admission.clone(),
            epoch,
            source,
            joined,
        );
    }
    wait_flight(&mut receiver, &admission, &account_cancel, app).await
}

#[allow(clippy::too_many_arguments)]
fn spawn_owner_task(
    app: &Arc<App>,
    target: Target,
    account: String,
    account_cancel: CancellationToken,
    admission: crate::lifecycle::Admission,
    epoch: u64,
    source: Arc<str>,
    joined: JoinedFlight,
) {
    let app = app.clone();
    let tracker = app.tasks.clone();
    let cancel = account_cancel.child_token();
    let linked = cancel.clone();
    let done = CancellationToken::new();
    let monitor_done = done.clone();
    let stop = app.stop.clone();
    let suspend = admission.cancel.clone();
    tracker.spawn(async move {
        tokio::select! {
            _ = monitor_done.cancelled() => return,
            _ = suspend.cancelled() => {},
            _ = stop.cancelled() => {},
        }
        linked.cancel();
    });
    tracker.spawn(async move {
        let identity = joined.identity;
        let result = Work {
            app: &app,
            target: &target,
            account: &account,
            epoch,
            identity,
            foreground: &joined.foreground,
            hires: &joined.hires,
            admission: &admission,
            cancel: &cancel,
        }
        .run()
        .await;
        done.cancel();
        let mut flights = app
            .explore_artwork
            .flights
            .lock()
            .expect("artwork flights mutex poisoned");
        let key = (epoch, source);
        if flights
            .get(&key)
            .is_some_and(|flight| flight.identity == identity)
            && let Some(flight) = flights.remove(&key)
        {
            let _ = flight.sender.send(Some(result));
        }
    });
}

async fn wait_flight(
    receiver: &mut watch::Receiver<super::SharedResult>,
    admission: &crate::lifecycle::Admission,
    account_cancel: &CancellationToken,
    app: &App,
) -> Result<Option<StoredSet>> {
    loop {
        if admission.cancel.is_cancelled()
            || account_cancel.is_cancelled()
            || app.stop.is_cancelled()
            || !app.lifecycle.current(admission.cycle)
        {
            return Err(stale());
        }
        if let Some(result) = receiver.borrow().clone() {
            return Ok(result);
        }
        tokio::select! {
            biased;
            _ = admission.cancel.cancelled() => return Err(stale()),
            _ = account_cancel.cancelled() => return Err(stale()),
            _ = app.stop.cancelled() => return Err(stale()),
            changed = receiver.changed() => if changed.is_err() { return Ok(None); },
        }
    }
}

fn join(
    service: &ArtworkService,
    epoch: u64,
    source: &Arc<str>,
    foreground: bool,
    hires: bool,
    admission_cancel: &CancellationToken,
) -> Result<(watch::Receiver<super::SharedResult>, Option<JoinedFlight>)> {
    let mut flights = service
        .flights
        .lock()
        .expect("artwork flights mutex poisoned");
    let key = (epoch, source.clone());
    if flights
        .get(&key)
        .is_some_and(|flight| flight.admission_cancel.is_cancelled())
    {
        flights.remove(&key);
    }
    if let Some(flight) = flights.get_mut(&key) {
        let promoted = foreground && !flight.foreground.swap(true, Ordering::AcqRel);
        if hires {
            flight.hires.store(true, Ordering::Release);
        }
        if foreground {
            service.cpu.promote(flight.identity);
        }
        if promoted {
            service.priority_changed.notify_waiters();
        }
        return Ok((flight.sender.subscribe(), None));
    }
    if flights.len() >= 64 {
        return Err(stale());
    }
    let identity = service.identity();
    let fg = Arc::new(AtomicBool::new(foreground));
    let hi = Arc::new(AtomicBool::new(hires));
    let (sender, receiver) = watch::channel(None);
    flights.insert(
        key,
        Flight {
            identity,
            foreground: fg.clone(),
            hires: hi.clone(),
            admission_cancel: admission_cancel.clone(),
            sender,
        },
    );
    Ok((
        receiver,
        Some(JoinedFlight {
            identity,
            foreground: fg,
            hires: hi,
        }),
    ))
}

#[cfg(test)]
mod priority_tests;
